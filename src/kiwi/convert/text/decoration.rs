//! How the line of a decorated text looks, and the trim of the box of a text to its letters.
use std::collections::BTreeMap;

use crate::ir::{
    BlendMode, ColorRgba, DecorationLength, DecorationLook, DecorationStyle, LeadingTrim, NodeId,
    PaintKind, TextStyle,
};
use crate::kiwi::convert::node_import::NodeProjectionCtx;
use crate::kiwi::convert::paints::paint_from_kiwi;
use crate::kiwi::convert::utf::color_to_kiwi;
use crate::kiwi::schema_table::KiwiValue;

const STYLE: &str = "textDecorationStyle";
const THICKNESS: &str = "textDecorationThickness";
const OFFSET: &str = "textUnderlineOffset";
const PAINTS: &str = "textDecorationFillPaints";
const SKIP_INK: &str = "textDecorationSkipInk";
const TRIM: &str = "leadingTrim";

const PAINT_UNSUPPORTED: &str = "TextDecorationPaintUnsupported";
const PAINT_UNSUPPORTED_MESSAGE: &str = "the line under or through a text is painted with something other than one plain solid color without a variable; it keeps the color of the letters, or loses its variable";

fn enum_label(value: &KiwiValue) -> &str {
    value.as_str().unwrap_or("")
}

/// `RAW` 0 is how Figma writes that it chooses the length itself.
fn length_from_kiwi(value: &KiwiValue) -> Option<DecorationLength> {
    let number = value.field("value")?.as_f32().filter(|v| v.is_finite())?;
    match enum_label(value.field("units")?) {
        "PIXELS" => Some(DecorationLength::Pixels(number)),
        "PERCENT" => Some(DecorationLength::Percent(number)),
        _ if number == 0.0 => None,
        _ => Some(DecorationLength::Percent(number * 100.0)),
    }
}

fn length_to_kiwi(length: Option<DecorationLength>) -> KiwiValue {
    let (value, units) = match length {
        Some(DecorationLength::Pixels(value)) => (value, "PIXELS"),
        Some(DecorationLength::Percent(value)) => (value, "PERCENT"),
        None => (0.0, "RAW"),
    };
    KiwiValue::Object(BTreeMap::from([
        ("value".to_owned(), KiwiValue::Float(value)),
        ("units".to_owned(), KiwiValue::enum_named(units)),
    ]))
}

/// The color of a solid paint without a variable; its opacity becomes the alpha.
fn color_from_kiwi(paint: &KiwiValue) -> Option<ColorRgba> {
    let label = |key: &str| paint.field(key).map(enum_label);
    let is_plain = label("type") == Some("SOLID")
        && paint.field("visible").and_then(KiwiValue::as_bool) != Some(false)
        && matches!(label("blendMode"), None | Some("NORMAL"));
    let color = paint.field("color").filter(|_| is_plain)?;
    let channel = |key: &str| color.field(key).and_then(KiwiValue::as_f32);
    let opacity = paint.field("opacity").and_then(KiwiValue::as_f32);
    let alpha = channel("a").unwrap_or(1.0) * opacity.unwrap_or(1.0);
    Some(ColorRgba::new(
        channel("r")?,
        channel("g")?,
        channel("b")?,
        alpha,
    ))
}

fn color_to_paint(color: ColorRgba) -> KiwiValue {
    KiwiValue::Object(BTreeMap::from([
        ("type".to_owned(), KiwiValue::enum_named("SOLID")),
        (
            "color".to_owned(),
            color_to_kiwi(ColorRgba { a: 1.0, ..color }),
        ),
        ("opacity".to_owned(), KiwiValue::Float(color.a)),
        ("visible".to_owned(), KiwiValue::Bool(true)),
        ("blendMode".to_owned(), KiwiValue::enum_named("NORMAL")),
    ]))
}

/// Whether `nc` says anything about the look of its decoration.
pub(super) fn states_look(nc: &KiwiValue) -> bool {
    let fields = [STYLE, THICKNESS, OFFSET, PAINTS, SKIP_INK];
    fields.iter().any(|field| nc.field(field).is_some())
}

/// Gives `style` what `nc` states.
pub(super) fn read_decoration(nc: &KiwiValue, style: &mut TextStyle) {
    let look = &mut style.decoration_look;
    if let Some(value) = nc.field(STYLE) {
        look.style = match enum_label(value) {
            "DOTTED" => DecorationStyle::Dotted,
            "WAVY" => DecorationStyle::Wavy,
            _ => DecorationStyle::Solid,
        };
    }
    if let Some(value) = nc.field(THICKNESS) {
        look.thickness = length_from_kiwi(value);
    }
    if let Some(value) = nc.field(OFFSET) {
        look.offset = length_from_kiwi(value);
    }
    if let Some(paints) = nc.field(PAINTS).and_then(KiwiValue::as_array) {
        look.color = match paints {
            [paint] => color_from_kiwi(paint),
            _ => None,
        };
    }
    if let Some(skips) = nc.field(SKIP_INK).and_then(KiwiValue::as_bool) {
        look.skip_ink = Some(skips);
    }
    if let Some(value) = nc.field(TRIM) {
        style.leading_trim = match enum_label(value) {
            "CAP_HEIGHT" => LeadingTrim::CapHeight,
            _ => LeadingTrim::None,
        };
    }
}

/// Reports each paint of a decoration in the text `nc` that [`read_decoration`] cannot keep.
pub(in crate::kiwi::convert) fn report_decoration_paints(
    nc: &KiwiValue,
    node: &NodeId,
    ctx: &NodeProjectionCtx<'_>,
) {
    let table = nc
        .field("textData")
        .and_then(|text| text.field("styleOverrideTable"))
        .and_then(KiwiValue::as_array)
        .unwrap_or_default();
    for style in std::iter::once(nc).chain(table) {
        let paints = style.field(PAINTS).and_then(KiwiValue::as_array);
        let is_kept = match paints.unwrap_or_default() {
            [] => true,
            [paint] => {
                let (tokens, images) = (ctx.var_guid_to_token, ctx.wire_to_sha256);
                let paint = paint_from_kiwi(paint, ctx.schema, tokens, images);
                paint.visible
                    && paint.blend_mode == BlendMode::Normal
                    && matches!(
                        paint.kind,
                        PaintKind::Solid {
                            token_ref: None,
                            ..
                        }
                    )
            }
            _ => false,
        };
        if !is_kept {
            ctx.diagnostics.borrow_mut().record(
                PAINT_UNSUPPORTED,
                PAINT_UNSUPPORTED_MESSAGE,
                Some(node.as_str()),
            );
        }
    }
}

/// Writes what `style` changes, and what is a default where `states` says that something states the field already.
pub(in crate::kiwi::convert) fn emit_decoration(
    map: &mut BTreeMap<String, KiwiValue>,
    style: &TextStyle,
    states: impl Fn(&str) -> bool,
) {
    let DecorationLook {
        style: line,
        thickness,
        offset,
        color,
        skip_ink,
    } = style.decoration_look;
    let line_label = match line {
        DecorationStyle::Solid => "SOLID",
        DecorationStyle::Dotted => "DOTTED",
        DecorationStyle::Wavy => "WAVY",
    };
    let trim_label = match style.leading_trim {
        LeadingTrim::None => "NONE",
        LeadingTrim::CapHeight => "CAP_HEIGHT",
    };
    let paints = color.map(color_to_paint).into_iter().collect();
    for (field, is_set, value) in [
        (
            STYLE,
            line != DecorationStyle::Solid,
            KiwiValue::enum_named(line_label),
        ),
        (THICKNESS, thickness.is_some(), length_to_kiwi(thickness)),
        (OFFSET, offset.is_some(), length_to_kiwi(offset)),
        (PAINTS, color.is_some(), KiwiValue::Array(paints)),
        (
            SKIP_INK,
            skip_ink.is_some(),
            KiwiValue::Bool(skip_ink.unwrap_or(false)),
        ),
        (
            TRIM,
            style.leading_trim != LeadingTrim::None,
            KiwiValue::enum_named(trim_label),
        ),
    ] {
        if is_set || states(field) {
            map.insert(field.to_owned(), value);
        }
    }
}
