//! `variableWidthPoints` and `dynamicStrokeSettings` of a node.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{DynamicStroke, NodeRecord, StrokeLook, WidthPoint};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};

use super::blob_table::rows_of;
use super::utf::{guid_from_kiwi, is_unset_guid};

pub(super) const WIDTHS: &str = "variableWidthPoints";
pub(super) const DYNAMIC: &str = "dynamicStrokeSettings";
pub(super) const SEED: &str = "strokeSeed";
/// What makes a stroke follow a brush, which is a node that the language cannot say.
const BRUSH: &str = "strokeBrushGuid";

pub(super) const UNREADABLE: &str = "StrokeLookNotInText";
pub(super) const UNREADABLE_MESSAGE: &str = "the look of a stroke has parts that the language cannot say, such as a brush; they are not in the text, but stay in the .fig file";

/// The look of a node, and whether the file says more of it than the language can.
pub(super) fn from_kiwi(nc: &KiwiValue) -> (Option<Box<StrokeLook>>, bool) {
    let number = |value: &KiwiValue, name: &str| {
        let number = value.field(name).and_then(KiwiValue::as_f32);
        number.filter(|number| number.is_finite())
    };
    let point = |value: &KiwiValue| {
        Some(WidthPoint {
            position: number(value, "position")?,
            ascent: number(value, "ascent")?,
            descent: number(value, "descent")?,
            segment: value.field("segmentId").and_then(KiwiValue::as_i32)?,
        })
    };
    let points = rows_of(Some(nc), WIDTHS).iter().map(point);
    let points: Option<Vec<_>> = points.collect();
    let dynamic = nc.field(DYNAMIC).map(|own| {
        Some(DynamicStroke {
            frequency: number(own, "frequency")?,
            wiggle: number(own, "wiggle")?,
            smoothen: number(own, "smoothen")?,
        })
    });
    let seed = nc.field(SEED).map(|v| v.to_u64_strict().ok());
    let has_brush = nc
        .field(BRUSH)
        .and_then(guid_from_kiwi)
        .is_some_and(|brush| !is_unset_guid(brush));
    let says_more = has_brush || points.is_none() || dynamic == Some(None) || seed == Some(None);
    let look = StrokeLook {
        width_points: points.unwrap_or_default(),
        dynamic: dynamic.flatten(),
        stroke_seed: seed.flatten(),
    };
    ((!look.is_empty()).then(|| Box::new(look)), says_more)
}

fn object<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
}

const SIDE_WEIGHTS: [&str; 4] = [
    "borderTopWeight",
    "borderRightWeight",
    "borderBottomWeight",
    "borderLeftWeight",
];

/// The stored widths of the sides of `nc`, if they do not apply; the layer then has one width.
fn resting_weights(nc: &KiwiValue) -> impl Iterator<Item = (&'static str, f32)> {
    let applies = nc.field("borderStrokeWeightsIndependent");
    let rests = applies.and_then(KiwiValue::as_bool) != Some(true);
    let sides = SIDE_WEIGHTS.into_iter().filter(move |_| rests);
    sides.filter_map(|side| Some((side, nc.field(side)?.as_f32()?)))
}

/// Whether the text loses widths that rest: Figma mostly repeats the width of the stroke there.
pub(super) fn has_own_resting_weights(nc: &KiwiValue) -> bool {
    let weight = nc.field("strokeWeight").and_then(KiwiValue::as_f32);
    resting_weights(nc).any(|(_, side)| side != weight.unwrap_or(1.0))
}

pub(super) fn write(
    nc: &mut BTreeMap<String, KiwiValue>,
    node: &NodeRecord,
    raw: Option<&KiwiValue>,
    schema: &KiwiSchema,
) -> DesignResult<()> {
    if let Some(raw) = raw.filter(|_| node.stroke_weights.is_none()) {
        let resting = resting_weights(raw);
        nc.extend(resting.map(|(side, weight)| (side.to_owned(), KiwiValue::Float(weight))));
    }
    let own = node.stroke_look.as_deref();
    let widths = own.map_or(&[][..], |own| own.width_points.as_slice());
    let point = |point: &WidthPoint| {
        object([
            ("position", KiwiValue::Float(point.position)),
            ("ascent", KiwiValue::Float(point.ascent)),
            ("descent", KiwiValue::Float(point.descent)),
            ("segmentId", KiwiValue::Int(point.segment)),
        ])
    };
    let dynamic = own.and_then(|own| own.dynamic).map(|own| {
        object([
            ("frequency", KiwiValue::Float(own.frequency)),
            ("wiggle", KiwiValue::Float(own.wiggle)),
            ("smoothen", KiwiValue::Float(own.smoothen)),
        ])
    });
    let seed = own.and_then(|own| own.stroke_seed).map(KiwiValue::Uint64);
    let widths = (!widths.is_empty()).then(|| KiwiValue::Array(widths.iter().map(point).collect()));
    let stored = raw.map(|raw| (raw, from_kiwi(raw).0.unwrap_or_default()));
    for (field, value, is_read) in [
        (
            WIDTHS,
            widths,
            stored
                .as_ref()
                .is_none_or(|(_, look)| !look.width_points.is_empty()),
        ),
        (
            DYNAMIC,
            dynamic,
            stored
                .as_ref()
                .is_none_or(|(_, look)| look.dynamic.is_some()),
        ),
        (
            SEED,
            seed,
            stored
                .as_ref()
                .is_none_or(|(_, look)| look.stroke_seed.is_some()),
        ),
    ] {
        if let Some(value) = value {
            if schema.field_of("NodeChange", field).is_none() {
                return Err(DesignError::Codec(format!(
                    "node `{}` ({}): the .fig version of this file has no `{field}`",
                    node.name, node.id
                )));
            }
            nc.insert(field.to_owned(), value);
        } else if !is_read && let Some(kept) = raw.and_then(|raw| raw.field(field)) {
            // Stored, but in a way that the text could not say.
            nc.insert(field.to_owned(), kept.clone());
        }
    }
    Ok(())
}
