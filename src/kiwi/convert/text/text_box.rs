//! How a text sits in its box, on a node and in a `symbolOverrides` row.

use std::collections::BTreeMap;

use crate::ir::{LayerTextBoxOverride, TextAlign, TextAlignVertical, TextGrowth};
use crate::kiwi::schema_table::KiwiValue;

/// The fields that `nc` states, without the list, which its text holds; a label that this version does not know counts as the default of Figma.
pub(in crate::kiwi::convert) fn from_wire(nc: &KiwiValue) -> LayerTextBoxOverride {
    let label = |key: &str| nc.field(key).and_then(KiwiValue::as_str);
    LayerTextBoxOverride {
        growth: label("textAutoResize").map(|label| match label {
            "WIDTH_AND_HEIGHT" => TextGrowth::WidthAndHeight,
            "HEIGHT" => TextGrowth::Height,
            _ => TextGrowth::None,
        }),
        truncates: label("textTruncation").map(|label| label == "ENDING"),
        max_lines: nc
            .field("maxLines")
            .and_then(KiwiValue::as_i32)
            .map(|lines| u32::try_from(lines).unwrap_or(0)),
        align: label("textAlignHorizontal").map(|label| match label {
            "CENTER" => TextAlign::Center,
            "RIGHT" => TextAlign::Right,
            "JUSTIFIED" => TextAlign::Justified,
            _ => TextAlign::Left,
        }),
        align_vertical: label("textAlignVertical").map(|label| match label {
            "CENTER" => TextAlignVertical::Center,
            "BOTTOM" => TextAlignVertical::Bottom,
            _ => TextAlignVertical::Top,
        }),
        list: None,
    }
}

/// The wire fields of what `text_box` states, without the list.
pub(in crate::kiwi::convert) fn to_wire(
    text_box: &LayerTextBoxOverride,
) -> BTreeMap<String, KiwiValue> {
    let growth = text_box.growth.map(|growth| match growth {
        TextGrowth::None => "NONE",
        TextGrowth::WidthAndHeight => "WIDTH_AND_HEIGHT",
        TextGrowth::Height => "HEIGHT",
    });
    let truncation = text_box
        .truncates
        .map(|truncates| if truncates { "ENDING" } else { "DISABLED" });
    let align = text_box.align.map(|align| match align {
        TextAlign::Left => "LEFT",
        TextAlign::Center => "CENTER",
        TextAlign::Right => "RIGHT",
        TextAlign::Justified => "JUSTIFIED",
    });
    let align_vertical = text_box.align_vertical.map(|align| match align {
        TextAlignVertical::Top => "TOP",
        TextAlignVertical::Center => "CENTER",
        TextAlignVertical::Bottom => "BOTTOM",
    });
    let labels = [
        ("textAutoResize", growth),
        ("textTruncation", truncation),
        ("textAlignHorizontal", align),
        ("textAlignVertical", align_vertical),
    ];
    let labels = labels
        .into_iter()
        .filter_map(|(key, label)| Some((key.to_owned(), KiwiValue::enum_named(label?))));
    let lines = text_box
        .max_lines
        .map(|lines| ("maxLines".to_owned(), KiwiValue::Int(lines as i32)));
    labels.chain(lines).collect()
}
