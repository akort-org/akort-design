//! OpenType features and the fields of a text or character style that hold them.
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::set_opentype_feature;
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};

const ON: &str = "toggledOnOTFeatures";
const OFF: &str = "toggledOffOTFeatures";
const NORMAL: &str = "NORMAL";
const CAPS: &str = "fontVariantCaps";

/// Tag, field and what the field says where it is absent.
const FLAGS: [(&str, &str, bool); 6] = [
    ("liga", "fontVariantCommonLigatures", true),
    ("calt", "fontVariantContextualLigatures", true),
    ("dlig", "fontVariantDiscretionaryLigatures", false),
    ("hlig", "fontVariantHistoricalLigatures", false),
    ("ordn", "fontVariantOrdinal", false),
    ("zero", "fontVariantSlashedZero", false),
];

/// A value of a field and the tags it turns on.
type Variant = (&'static str, &'static [&'static str]);

/// Field, the enum of its values, and its values but `NORMAL`.
const VARIANTS: [(&str, &str, &[Variant]); 5] = [
    (
        "fontVariantNumericFigure",
        "FontVariantNumericFigure",
        &[("LINING", &["lnum"]), ("OLDSTYLE", &["onum"])],
    ),
    (
        "fontVariantNumericSpacing",
        "FontVariantNumericSpacing",
        &[("PROPORTIONAL", &["pnum"]), ("TABULAR", &["tnum"])],
    ),
    (
        "fontVariantNumericFraction",
        "FontVariantNumericFraction",
        &[("DIAGONAL", &["frac"]), ("STACKED", &["afrc"])],
    ),
    (
        CAPS,
        "FontVariantCaps",
        &[
            ("SMALL", &["smcp"]),
            ("ALL_SMALL", &["smcp", "c2sc"]),
            ("PETITE", &["pcap"]),
            ("ALL_PETITE", &["pcap", "c2pc"]),
            ("UNICASE", &["unic"]),
            ("TITLING", &["titl"]),
        ],
    ),
    (
        "fontVariantPosition",
        "FontVariantPosition",
        &[("SUB", &["subs"]), ("SUPER", &["sups"])],
    ),
];

type Features = BTreeMap<String, u32>;

/// Whether a field of its own states the feature, beside the lists of tags.
pub(in crate::kiwi::convert) fn is_variant_feature(tag: &str) -> bool {
    let mut values = VARIANTS.iter().flat_map(|variant| variant.2);
    FLAGS.iter().any(|flag| flag.0 == tag) || values.any(|value| value.1.contains(&tag))
}

/// The features that one field states, or `None` where it is absent. A default is stated as such.
fn stated_by(nc: &KiwiValue, field: &str) -> Option<Features> {
    let value = nc.field(field)?;
    if let Some((tag, _, _)) = FLAGS.iter().find(|flag| flag.1 == field) {
        return Some(Features::from([(
            (*tag).to_owned(),
            u32::from(value.as_bool()?),
        )]));
    }
    if let Some((_, _, values)) = VARIANTS.iter().find(|variant| variant.0 == field) {
        let name = value.as_str()?;
        let on = values.iter().find(|value| value.0 == name);
        let on = on.map_or(&[][..], |value| value.1);
        let tags = values.iter().flat_map(|value| value.1);
        let state = |tag: &&str| ((*tag).to_owned(), u32::from(on.contains(tag)));
        return Some(tags.map(state).collect());
    }
    let tags = value.as_array()?.iter().filter_map(KiwiValue::as_str);
    let state = |tag: &str| (tag.to_ascii_lowercase(), u32::from(field == ON));
    Some(tags.map(state).collect())
}

fn fields() -> impl Iterator<Item = &'static str> {
    let flags = FLAGS.iter().map(|flag| flag.1);
    let variants = VARIANTS.iter().map(|variant| variant.0);
    // The lists come last: they may turn on what a flag turns off.
    flags.chain(variants).chain([ON, OFF])
}

/// Every feature that `nc` states, defaults included.
pub(super) fn stated_features(nc: &KiwiValue) -> Features {
    fields()
        .filter_map(|field| stated_by(nc, field))
        .fold(Features::new(), |mut all, stated| {
            all.extend(stated);
            all
        })
}

/// The features of a style that states `nc` over `base`, without what is a default.
pub(super) fn features_over(nc: &KiwiValue, base: &Features) -> Features {
    let mut features = base.clone();
    for (field, on) in [(ON, true), (OFF, false)] {
        if nc.field(field).is_some() {
            features.retain(|tag, value| !(is_listed(tag, *value) && (*value != 0) == on));
        }
    }
    for (tag, value) in stated_features(nc) {
        let is_default = FLAGS
            .iter()
            .any(|flag| flag.0 == tag && u32::from(flag.2) == value);
        let is_in = |list| {
            let listed = nc.field(list).and_then(KiwiValue::as_array);
            let mut tags = listed
                .unwrap_or_default()
                .iter()
                .filter_map(KiwiValue::as_str);
            tags.any(|listed| listed.eq_ignore_ascii_case(&tag))
        };
        if is_default && !is_in(ON) && !is_in(OFF) {
            features.remove(&tag);
        } else {
            set_opentype_feature(&mut features, &tag, value);
        }
    }
    features
}

/// Whether the feature is written into one of the two lists.
fn is_listed(tag: &str, value: u32) -> bool {
    let in_flag = FLAGS
        .iter()
        .any(|flag| flag.0 == tag && u32::from(flag.2) != value);
    let mut variant_tags = VARIANTS
        .iter()
        .filter(|variant| variant.0 != CAPS)
        .flat_map(|variant| variant.2)
        .flat_map(|value| value.1);
    let in_variant = variant_tags.any(|own| *own == tag) || matches!(tag, "smcp" | "c2sc");
    !in_flag && !in_variant
}

/// Writes `features`. A field they leave at its default is written too if `states` says that something states it already.
pub(in crate::kiwi::convert) fn emit_ot_features(
    map: &mut BTreeMap<String, KiwiValue>,
    features: &Features,
    schema: &KiwiSchema,
    states: impl Fn(&str) -> bool,
) -> DesignResult<()> {
    let mut left: BTreeSet<(&str, u32)> = features
        .iter()
        .map(|(tag, value)| (tag.as_str(), *value))
        .collect();
    let has_field = |field: &str| schema.field_of("NodeChange", field).is_some();
    for (tag, field, default) in FLAGS {
        if has_field(field) && left.remove(&(tag, u32::from(!default))) {
            map.insert(field.to_owned(), KiwiValue::Bool(!default));
        } else if states(field) {
            map.insert(field.to_owned(), KiwiValue::Bool(default));
        }
    }
    for (field, name, values) in VARIANTS {
        // The value with the most tags: `smcp` alone is one of its own.
        let fits = |value: &&Variant| {
            let is_plain = field != CAPS || value.1.contains(&"smcp");
            is_plain && value.1.iter().all(|tag| left.contains(&(*tag, 1)))
        };
        let best = values.iter().filter(fits).max_by_key(|value| value.1.len());
        match best {
            Some((variant, tags)) if schema.enum_value(name, variant).is_some() => {
                left.retain(|(tag, _)| !tags.contains(tag));
                map.insert(field.to_owned(), KiwiValue::enum_named(*variant));
            }
            _ if states(field) => {
                map.insert(field.to_owned(), KiwiValue::enum_named(NORMAL));
            }
            _ => {}
        }
    }
    let mut lists: [(&str, u32, Vec<KiwiValue>); 2] = [(ON, 1, Vec::new()), (OFF, 0, Vec::new())];
    let mut unwritable = Vec::new();
    for (tag, value) in left {
        let upper = tag.to_ascii_uppercase();
        let list = lists.iter_mut().find(|list| list.1 == value);
        match list.filter(|_| schema.enum_value("OpenTypeFeature", &upper).is_some()) {
            Some(list) => list.2.push(KiwiValue::enum_named(upper)),
            None => unwritable.push(format!("{tag}={value}")),
        }
    }
    if !unwritable.is_empty() {
        return Err(DesignError::Validation(format!(
            "OpenType features `{}` cannot be written to a .fig file: it can only turn a feature it knows on (1) or off (0), and only one of lnum/onum, pnum/tnum, frac/afrc and subs/sups",
            unwritable.join(", ")
        )));
    }
    for (field, _, tags) in lists {
        if !tags.is_empty() || states(field) {
            map.insert(field.to_owned(), KiwiValue::Array(tags));
        }
    }
    Ok(())
}
