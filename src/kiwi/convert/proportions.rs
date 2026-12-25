//! `proportionsConstrained` and `targetAspectRatio` of a node or an override row.

use std::collections::BTreeMap;

use crate::ir::{AspectRatio, Proportions, ProportionsOverride, RatioOverride};
use crate::kiwi::schema_table::KiwiValue;

use super::utf::vector_to_kiwi;

pub(super) const LOCK: &str = "proportionsConstrained";
pub(super) const RATIO: &str = "targetAspectRatio";

fn ratio(value: &KiwiValue) -> Option<AspectRatio> {
    let sides = value.field("value")?;
    let side = |name: &str| sides.field(name).and_then(KiwiValue::as_f32);
    AspectRatio::new(side("x")?, side("y")?)
}

pub(super) fn from_node(nc: &KiwiValue) -> Proportions {
    Proportions {
        locked: nc.field(LOCK).and_then(KiwiValue::as_bool) == Some(true),
        ratio: nc.field(RATIO).and_then(ratio),
    }
}

pub(super) fn from_row(row: &KiwiValue) -> ProportionsOverride {
    // An empty object takes the ratio away.
    let or_none = |value| ratio(value).map_or(RatioOverride::None, RatioOverride::To);
    ProportionsOverride {
        locked: row.field(LOCK).and_then(KiwiValue::as_bool),
        ratio: row.field(RATIO).map(or_none),
    }
}

fn ratio_to_kiwi(ratio: Option<AspectRatio>) -> KiwiValue {
    let sides = ratio.map(|ratio| vector_to_kiwi(ratio.width, ratio.height));
    let sides = sides.map(|sides| ("value".to_owned(), sides));
    KiwiValue::Object(sides.into_iter().collect())
}

/// `states_lock`: the file states the lock of this node, so `false` is written too.
pub(super) fn write_node(
    nc: &mut BTreeMap<String, KiwiValue>,
    own: Proportions,
    states_lock: bool,
) {
    if own.locked || states_lock {
        nc.insert(LOCK.to_owned(), KiwiValue::Bool(own.locked));
    }
    if own.ratio.is_some() {
        nc.insert(RATIO.to_owned(), ratio_to_kiwi(own.ratio));
    }
}

pub(super) fn write_row(row: &mut BTreeMap<String, KiwiValue>, own: ProportionsOverride) {
    if let Some(locked) = own.locked {
        row.insert(LOCK.to_owned(), KiwiValue::Bool(locked));
    }
    let ratio = own.ratio.map(|ratio| match ratio {
        RatioOverride::None => None,
        RatioOverride::To(ratio) => Some(ratio),
    });
    if let Some(ratio) = ratio {
        row.insert(RATIO.to_owned(), ratio_to_kiwi(ratio));
    }
}
