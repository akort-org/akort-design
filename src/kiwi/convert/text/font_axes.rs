//! The axes of a variable font: `fontVariations`, whose weight is the font weight of the style.
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{TextStyle, WEIGHT_AXIS, set_font_axis};
use crate::kiwi::schema_table::KiwiValue;

use super::{FontFaces, font_style_name, infer_font_weight_and_italic};

pub(in crate::kiwi::convert) const FONT_VARIATIONS: &str = "fontVariations";

/// The names Figma gives to the axes that every font means the same by.
const NAMES: [(&str, &str); 8] = [
    (WEIGHT_AXIS, "Weight"),
    ("wdth", "Width"),
    ("slnt", "Slant"),
    ("ital", "Italic"),
    ("opsz", "Optical Size"),
    ("FILL", "Fill"),
    ("GRAD", "Grade"),
    ("ROND", "Roundness"),
];

/// Tag, name and value of an axis.
fn axis_from_kiwi(axis: &KiwiValue) -> Option<(String, &str, f32)> {
    let tag = axis.field("axisTag")?.as_u32()?.to_be_bytes();
    // Only such a tag can stand in a text; `unsaid` reports another.
    let is_tag = tag.iter().all(|byte| matches!(byte, b' '..=b'~'));
    let tag = String::from_utf8(tag.to_vec()).ok().filter(|_| is_tag)?;
    let name = axis.field("axisName").and_then(KiwiValue::as_str);
    let value = axis.field("value")?.as_f32()?;
    value.is_finite().then(|| (tag, name.unwrap_or(""), value))
}

/// Whether `nc` states an axis whose tag cannot stand in a text.
pub(in crate::kiwi::convert) fn has_unsaid_axis(nc: &KiwiValue) -> bool {
    let axes = nc.field(FONT_VARIATIONS).and_then(KiwiValue::as_array);
    let mut axes = axes.into_iter().flatten();
    axes.any(|axis| axis.field("axisTag").is_some() && axis_from_kiwi(axis).is_none())
}

/// The axes that `nc` states; `None` where it states none, not even an empty list.
fn stated(nc: &KiwiValue) -> Option<Vec<(String, &str, f32)>> {
    let axes = nc.field(FONT_VARIATIONS)?.as_array()?;
    Some(axes.iter().filter_map(axis_from_kiwi).collect())
}

/// Gives `style`, whose font is already that of `nc`, the axes that `nc` states. A font name of its own starts anew.
pub(super) fn read_font_axes(nc: &KiwiValue, style: &mut TextStyle) {
    let stated = stated(nc);
    if stated.is_none() && nc.field("fontName").is_none() {
        return;
    }
    style.font_axes.clear();
    style.font.weight = infer_font_weight_and_italic(&style.font.style).0;
    for (tag, _, value) in stated.unwrap_or_default() {
        set_font_axis(style, &tag, value);
    }
}

fn axis_to_kiwi(tag: &str, name: &str, value: f32) -> DesignResult<KiwiValue> {
    let bytes: [u8; 4] = tag.as_bytes().try_into().map_err(|_| {
        DesignError::Validation(format!(
            "font axis `{tag}` does not have a tag of four letters"
        ))
    })?;
    Ok(KiwiValue::Object(BTreeMap::from([
        (
            "axisTag".to_owned(),
            KiwiValue::Uint(u32::from_be_bytes(bytes)),
        ),
        ("axisName".to_owned(), KiwiValue::String(name.to_owned())),
        ("value".to_owned(), KiwiValue::Float(value)),
    ])))
}

/// Writes the axes of `style` where the name of its font does not say them all, or where `raw` or `is_stated` has some.
///
/// The axes of `raw` keep their order and names.
pub(in crate::kiwi::convert) fn emit_font_axes(
    map: &mut BTreeMap<String, KiwiValue>,
    style: &TextStyle,
    faces: &FontFaces,
    raw: Option<&KiwiValue>,
    is_stated: bool,
) -> DesignResult<()> {
    let known = raw.and_then(stated);
    let named_weight = infer_font_weight_and_italic(&font_style_name(&style.font, faces).name).0;
    let is_named = style.font_axes.is_empty() && style.font.weight == named_weight;
    if is_named && known.is_none() && !is_stated {
        return Ok(());
    }
    let known = known.unwrap_or_default();
    let mut left = style.font_axes.clone();
    if !is_named || known.iter().any(|axis| axis.0 == WEIGHT_AXIS) {
        // A weight between two whole numbers is kept beside the rounded one.
        let exact = left.remove(WEIGHT_AXIS);
        let exact = exact.filter(|exact| exact.round() == f32::from(style.font.weight));
        let weight = exact.unwrap_or(f32::from(style.font.weight));
        left.insert(WEIGHT_AXIS.to_owned(), weight);
    }
    let mut axes = Vec::with_capacity(left.len());
    for (tag, name, _) in &known {
        if let Some(value) = left.remove(tag) {
            axes.push(axis_to_kiwi(tag, name, value)?);
        }
    }
    for (tag, value) in left {
        let name = NAMES.iter().find(|name| name.0 == tag);
        axes.push(axis_to_kiwi(
            &tag,
            name.map_or(&*tag, |name| name.1),
            value,
        )?);
    }
    map.insert(FONT_VARIATIONS.to_owned(), KiwiValue::Array(axes));
    Ok(())
}
