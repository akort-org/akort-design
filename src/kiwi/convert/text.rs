use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CompiledGeometry, FontFaceData, FontSpec,
    LetterSpacing, LineHeight, ListStyle, NodeRecord, Paint, PaintKind, PreservedFigData,
    TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration, TextRun,
    TextStyle, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue, decode_message_exact_with_budget};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{BlobTable, reserve_kiwi_entry};
use super::derived_text::build_derived_text_from_shaped;

use super::paints::{
    extract_raw_override_non_solid_paints, paint_from_kiwi, paint_to_kiwi,
    remap_raw_paint_image_hash, solid_wire_alpha, text_color_paint, text_default_paints,
};
use super::utf::{
    color_to_kiwi, guid_from_kiwi, is_unset_guid, utf8_offset_to_utf16, utf16_offset_to_utf8,
};
use super::variables::make_variable_alias_data;

pub(super) fn infer_font_weight_and_italic(style: &str) -> (u16, bool) {
    let compact: String = style
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let italic = compact.contains("italic") || compact.contains("oblique");
    let weight = if compact.contains("thin") || compact.contains("hairline") {
        100
    } else if compact.contains("extralight") || compact.contains("ultralight") {
        200
    } else if compact.contains("light") {
        300
    } else if compact.contains("medium") {
        500
    } else if compact.contains("semibold") || compact.contains("demibold") {
        600
    } else if compact.contains("extrabold") || compact.contains("ultrabold") {
        800
    } else if compact.contains("bold") {
        700
    } else if compact.contains("black") || compact.contains("heavy") {
        900
    } else {
        400
    };
    (weight, italic)
}

pub(super) fn synthesize_font_style(font: &FontSpec) -> String {
    let default_regular = font.style.eq_ignore_ascii_case("regular");
    if !font.style.is_empty() && !(default_regular && (font.weight != 400 || font.italic)) {
        return font.style.clone();
    }
    let base = match font.weight {
        ..=150 => "Thin",
        151..=250 => "ExtraLight",
        251..=350 => "Light",
        351..=450 => "Regular",
        451..=550 => "Medium",
        551..=650 => "SemiBold",
        651..=750 => "Bold",
        751..=850 => "ExtraBold",
        851.. => "Black",
    };
    if font.italic {
        if base == "Regular" {
            "Italic".to_owned()
        } else {
            format!("{base} Italic")
        }
    } else {
        base.to_owned()
    }
}

pub(super) fn line_height_from_kiwi(val: &KiwiValue) -> LineHeight {
    let v = val
        .field("value")
        .and_then(KiwiValue::as_f32)
        .unwrap_or(f32::NAN);
    let units = val
        .field("units")
        .and_then(KiwiValue::as_str)
        .unwrap_or("PERCENT");
    if !v.is_finite() {
        return LineHeight::Auto;
    }
    match units {
        "PIXELS" => LineHeight::Pixels(v),
        "RAW" => LineHeight::Percent(v * 100.0),
        "PERCENT" if (v - 100.0).abs() < 1e-4 => LineHeight::Auto,
        "PERCENT" => LineHeight::Percent(v),
        _ => LineHeight::Auto,
    }
}

pub(super) fn line_height_to_kiwi(lh: LineHeight) -> KiwiValue {
    let mut map = BTreeMap::new();
    match lh {
        LineHeight::Auto => {
            map.insert("value".to_owned(), KiwiValue::Float(100.0));
            map.insert("units".to_owned(), KiwiValue::enum_named("PERCENT"));
        }
        LineHeight::Pixels(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v));
            map.insert("units".to_owned(), KiwiValue::enum_named("PIXELS"));
        }
        LineHeight::Percent(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v / 100.0));
            map.insert("units".to_owned(), KiwiValue::enum_named("RAW"));
        }
    }
    KiwiValue::Object(map)
}

pub(super) fn letter_spacing_from_kiwi(val: &KiwiValue) -> LetterSpacing {
    let v = val
        .field("value")
        .and_then(KiwiValue::as_f32)
        .filter(|x| x.is_finite())
        .unwrap_or(0.0);
    let units = val
        .field("units")
        .and_then(KiwiValue::as_str)
        .unwrap_or("PIXELS");
    match units {
        "PIXELS" => LetterSpacing::Pixels(v),
        _ => LetterSpacing::Percent(v),
    }
}

pub(super) fn letter_spacing_to_kiwi(ls: LetterSpacing) -> KiwiValue {
    let mut map = BTreeMap::new();
    match ls {
        LetterSpacing::Pixels(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v));
            map.insert("units".to_owned(), KiwiValue::enum_named("PIXELS"));
        }
        LetterSpacing::Percent(v) => {
            map.insert("value".to_owned(), KiwiValue::Float(v));
            map.insert("units".to_owned(), KiwiValue::enum_named("PERCENT"));
        }
    }
    KiwiValue::Object(map)
}

pub(super) fn text_case_from_wire(s: Option<&str>) -> TextCase {
    match s {
        Some("UPPER") => TextCase::Upper,
        Some("LOWER") => TextCase::Lower,
        Some("TITLE") => TextCase::Title,
        Some("SMALL_CAPS") => TextCase::SmallCaps,
        Some("SMALL_CAPS_FORCED") => TextCase::SmallCapsForced,
        _ => TextCase::Original,
    }
}

pub(super) fn text_case_to_wire(c: TextCase) -> &'static str {
    match c {
        TextCase::Original => "ORIGINAL",
        TextCase::Upper => "UPPER",
        TextCase::Lower => "LOWER",
        TextCase::Title => "TITLE",
        TextCase::SmallCaps => "SMALL_CAPS",
        TextCase::SmallCapsForced => "SMALL_CAPS_FORCED",
    }
}

pub(super) fn text_decoration_from_wire(s: Option<&str>) -> TextDecoration {
    match s {
        Some("UNDERLINE") => TextDecoration::Underline,
        Some("STRIKETHROUGH") => TextDecoration::Strikethrough,
        _ => TextDecoration::None,
    }
}

pub(super) fn text_decoration_to_wire(d: TextDecoration) -> &'static str {
    match d {
        TextDecoration::None => "NONE",
        TextDecoration::Underline => "UNDERLINE",
        TextDecoration::Strikethrough => "STRIKETHROUGH",
    }
}

pub(super) fn text_style_from_nc(
    nc: &KiwiValue,
    base: &TextStyle,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> TextStyle {
    text_style_from_nc_with_mode(nc, base, schema, var_guid_to_token, wire_to_sha256, false)
}

fn text_style_from_nc_with_mode(
    nc: &KiwiValue,
    base: &TextStyle,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
    plain_solid_fill_only: bool,
) -> TextStyle {
    let mut style = base.clone();
    if let Some(fn_obj) = nc.field("fontName") {
        let family = fn_obj
            .field("family")
            .and_then(KiwiValue::as_str)
            .unwrap_or(&base.font.family)
            .to_owned();
        let style_name = fn_obj
            .field("style")
            .and_then(KiwiValue::as_str)
            .unwrap_or(&base.font.style)
            .to_owned();
        let (weight, italic) = infer_font_weight_and_italic(&style_name);
        style.font = FontSpec {
            family,
            style: style_name,
            weight,
            italic,
        };
    }
    if let Some(fs) = nc.field("fontSize").and_then(KiwiValue::as_f32)
        && fs.is_finite()
    {
        style.font_size = fs;
    }
    if let Some(lh) = nc.field("lineHeight") {
        style.line_height = line_height_from_kiwi(lh);
    }
    if let Some(ls) = nc.field("letterSpacing") {
        style.letter_spacing = letter_spacing_from_kiwi(ls);
    }
    if let Some(tc) = nc.field("textCase").and_then(KiwiValue::as_str) {
        style.text_case = text_case_from_wire(Some(tc));
    }
    if let Some(td) = nc.field("textDecoration").and_then(KiwiValue::as_str) {
        style.decoration = text_decoration_from_wire(Some(td));
    }
    if let Some(paints) = nc.field("fillPaints").and_then(KiwiValue::as_array)
        && let Some(first) = paints.first()
    {
        let converted = paint_from_kiwi(first, schema, var_guid_to_token, wire_to_sha256);
        let plain_solid = paints.len() == 1
            && converted.visible
            && (converted.opacity - 1.0).abs() <= 1e-6
            && converted.blend_mode == BlendMode::Normal;
        if !plain_solid_fill_only || plain_solid {
            set_solid_text_paint(&mut style, &converted);
        }
    }
    if let Some(on) = nc
        .field("toggledOnOTFeatures")
        .and_then(KiwiValue::as_array)
    {
        for item in on {
            if let Some(tag) = item.as_str() {
                style.opentype_features.insert(tag.to_owned(), 1);
            }
        }
    }
    if let Some(off) = nc
        .field("toggledOffOTFeatures")
        .and_then(KiwiValue::as_array)
    {
        for item in off {
            if let Some(tag) = item.as_str() {
                style.opentype_features.insert(tag.to_owned(), 0);
            }
        }
    }
    style
}

/// Colours `style` with a solid paint; `TextStyle` cannot hold any other kind.
fn set_solid_text_paint(style: &mut TextStyle, paint: &Paint) {
    if let PaintKind::Solid { color, token_ref } = &paint.kind {
        let mut color = *color;
        // `TextStyle` has no opacity, so its colour alpha carries the paint's.
        if paint.opacity != 1.0 {
            color.a = (color.a * paint.opacity).clamp(0.0, 1.0);
        }
        style.color = Some(color);
        style.color_token.clone_from(token_ref);
    }
}

/// The shared fill style paint of a `styleOverrideTable` row that states no paint itself.
fn run_style_paint<'a>(
    entry: &KiwiValue,
    style_paints: &'a BTreeMap<WireGuid, Vec<Paint>>,
) -> Option<&'a Paint> {
    let inline = entry.field("fillPaints").and_then(KiwiValue::as_array);
    if inline.is_some_and(|paints| !paints.is_empty()) {
        return None;
    }
    let guid = entry
        .field("styleIdForFill")
        .and_then(|style| style.field("guid"))
        .and_then(guid_from_kiwi)
        .or_else(|| entry.field("inheritFillStyleID").and_then(guid_from_kiwi))
        .filter(|guid| !is_unset_guid(*guid))?;
    style_paints.get(&guid)?.first()
}

pub(super) fn text_data_from_nc(
    nc: &KiwiValue,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
) -> TextData {
    text_data_from_nc_with_styles(nc, schema, var_guid_to_token, wire_to_sha256, None)
}

/// Like `text_data_from_nc`; runs that name a fill style but no paint take theirs from `style_paints`.
pub(super) fn text_data_from_nc_with_styles(
    nc: &KiwiValue,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
    style_paints: Option<&BTreeMap<WireGuid, Vec<Paint>>>,
) -> TextData {
    let default_style = text_style_from_nc_with_mode(
        nc,
        &TextStyle::default(),
        schema,
        var_guid_to_token,
        wire_to_sha256,
        true,
    );
    let td = nc.field("textData");
    let content = td
        .and_then(|t| t.field("characters"))
        .and_then(KiwiValue::as_str)
        .unwrap_or("")
        .to_owned();

    let mut override_map: BTreeMap<u32, TextStyle> = BTreeMap::new();
    if let Some(table) = td
        .and_then(|t| t.field("styleOverrideTable"))
        .and_then(KiwiValue::as_array)
    {
        for entry in table {
            let sid = entry
                .field("styleID")
                .and_then(KiwiValue::as_u32)
                .unwrap_or(0);
            if sid == 0 {
                continue;
            }
            let mut style = text_style_from_nc(
                entry,
                &default_style,
                schema,
                var_guid_to_token,
                wire_to_sha256,
            );
            if let Some(paint) = style_paints.and_then(|paints| run_style_paint(entry, paints)) {
                set_solid_text_paint(&mut style, paint);
            }
            override_map.insert(sid, style);
        }
    }

    let mut runs = Vec::new();
    if let Some(char_ids) = td
        .and_then(|t| t.field("characterStyleIDs"))
        .and_then(KiwiValue::as_array)
        && !char_ids.is_empty()
        && !override_map.is_empty()
    {
        let ids: Vec<u32> = char_ids.iter().map(|v| v.as_u32().unwrap_or(0)).collect();
        let mut run_start = 0_usize;
        let mut cur_id = ids[0];
        for i in 1..=ids.len() {
            if i == ids.len() || ids[i] != cur_id {
                if cur_id != 0
                    && let Some(style) = override_map.get(&cur_id)
                {
                    let start = utf16_offset_to_utf8(&content, run_start);
                    let end = utf16_offset_to_utf8(&content, i);
                    if start < end {
                        runs.push(TextRun {
                            start,
                            end,
                            style: style.clone(),
                        });
                    }
                }
                if i < ids.len() {
                    cur_id = ids[i];
                    run_start = i;
                }
            }
        }
    }

    let align = match nc.field("textAlignHorizontal").and_then(KiwiValue::as_str) {
        Some("CENTER") => TextAlign::Center,
        Some("RIGHT") => TextAlign::Right,
        Some("JUSTIFIED") => TextAlign::Justified,
        _ => TextAlign::Left,
    };
    let align_vertical = match nc.field("textAlignVertical").and_then(KiwiValue::as_str) {
        Some("CENTER") => TextAlignVertical::Center,
        Some("BOTTOM") => TextAlignVertical::Bottom,
        _ => TextAlignVertical::Top,
    };
    let auto_resize = if nc.field("textTruncation").and_then(KiwiValue::as_str) == Some("ENDING") {
        TextAutoResize::Truncate
    } else {
        match nc.field("textAutoResize").and_then(KiwiValue::as_str) {
            Some("WIDTH_AND_HEIGHT") => TextAutoResize::WidthAndHeight,
            Some("HEIGHT") => TextAutoResize::Height,
            _ => TextAutoResize::None,
        }
    };
    let list_style = match td
        .and_then(|t| t.field("lines"))
        .and_then(KiwiValue::as_array)
        .and_then(|lines| lines.first())
        .and_then(|l| l.field("lineType"))
        .and_then(KiwiValue::as_str)
    {
        Some("ORDERED_LIST") => ListStyle::Ordered,
        Some("UNORDERED_LIST") => ListStyle::Unordered,
        _ => ListStyle::None,
    };
    let max_lines = nc
        .field("maxLines")
        .and_then(KiwiValue::as_i32)
        .and_then(|v| (v > 0).then_some(v as u32));

    TextData {
        content,
        default_style,
        runs,
        align,
        align_vertical,
        auto_resize,
        paragraph_spacing: nc
            .field("paragraphSpacing")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0),
        paragraph_indent: nc
            .field("paragraphIndent")
            .and_then(KiwiValue::as_f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0),
        list_style,
        max_lines,
    }
}

pub(super) fn font_name_to_kiwi(font: &FontSpec) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("family".to_owned(), KiwiValue::String(font.family.clone()));
    map.insert(
        "style".to_owned(),
        KiwiValue::String(synthesize_font_style(font)),
    );
    map.insert("postscript".to_owned(), KiwiValue::String(String::new()));
    KiwiValue::Object(map)
}

pub(super) fn emit_ot_features(
    map: &mut BTreeMap<String, KiwiValue>,
    features: &BTreeMap<String, u32>,
    schema: &KiwiSchema,
) {
    let mut on = Vec::new();
    let mut off = Vec::new();
    for (tag, &val) in features {
        let upper = tag.to_ascii_uppercase();
        if schema.enum_value("OpenTypeFeature", &upper).is_none() {
            continue;
        }
        if val != 0 {
            on.push(KiwiValue::enum_named(upper));
        } else {
            off.push(KiwiValue::enum_named(upper));
        }
    }
    if !on.is_empty() {
        map.insert("toggledOnOTFeatures".to_owned(), KiwiValue::Array(on));
    }
    if !off.is_empty() {
        map.insert("toggledOffOTFeatures".to_owned(), KiwiValue::Array(off));
    }
}

fn solid_parts(paint: Option<&Paint>) -> Option<(ColorRgba, Option<&str>)> {
    match &paint?.kind {
        PaintKind::Solid { color, token_ref } => Some((*color, token_ref.as_deref())),
        _ => None,
    }
}

/// Whether a span paint repeats the node default, so the span can inherit it.
fn same_text_paint(
    doc: &AkDesignDocument,
    span: (ColorRgba, Option<&str>),
    default: (ColorRgba, Option<&str>),
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
) -> bool {
    match (span.1, default.1) {
        (Some(a), Some(b)) => match (resolve_var_guid(a), resolve_var_guid(b)) {
            (Some((a, _)), Some((b, _))) => a == b,
            _ => crate::ir::same_text_color_source(doc, span, default),
        },
        _ => crate::ir::same_text_color_source(doc, span, default),
    }
}

pub(super) fn build_text_data_kiwi(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    text: &TextData,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &BTreeMap<String, String>,
    raw_text_data: Option<&KiwiValue>,
) -> DesignResult<KiwiValue> {
    let mut td = BTreeMap::new();
    td.insert(
        "characters".to_owned(),
        KiwiValue::String(text.content.clone()),
    );

    let line_type = match text.list_style {
        ListStyle::Ordered => "ORDERED_LIST",
        ListStyle::Unordered => "UNORDERED_LIST",
        ListStyle::None => "PLAIN",
    };
    let line_count = text.content.split('\n').count().max(1);
    let mut lines = Vec::with_capacity(line_count);
    for idx in 0..line_count {
        let mut lm = BTreeMap::new();
        lm.insert("lineType".to_owned(), KiwiValue::enum_named(line_type));
        lm.insert("styleId".to_owned(), KiwiValue::Int(0));
        lm.insert("indentationLevel".to_owned(), KiwiValue::Int(0));
        lm.insert(
            "sourceDirectionality".to_owned(),
            KiwiValue::enum_named("AUTO"),
        );
        lm.insert("listStartOffset".to_owned(), KiwiValue::Int(0));
        lm.insert(
            "isFirstLineOfList".to_owned(),
            KiwiValue::Bool(idx == 0 && text.list_style != ListStyle::None),
        );
        lines.push(KiwiValue::Object(lm));
    }
    td.insert("lines".to_owned(), KiwiValue::Array(lines));

    let raw_non_solid_paints = extract_raw_override_non_solid_paints(raw_text_data, sha256_to_wire);
    let raw_char_ids: Vec<u32> = raw_text_data
        .and_then(|r| r.field("characterStyleIDs"))
        .and_then(KiwiValue::as_array)
        .map(|arr| arr.iter().map(|v| v.as_u32().unwrap_or(0)).collect())
        .unwrap_or_default();

    if !text.runs.is_empty() {
        let u16_len = text.content.encode_utf16().count();
        let mut char_ids = vec![0_u32; u16_len];
        let mut style_entries: Vec<(u32, &TextStyle, Option<u32>)> = Vec::new();
        let mut style_key_to_id: BTreeMap<(String, Option<u32>), u32> = BTreeMap::new();
        let mut next_id = 1_u32;

        for run in &text.runs {
            let u16_start = utf8_offset_to_utf16(&text.content, run.start);
            let u16_end = utf8_offset_to_utf16(&text.content, run.end).min(u16_len);
            let matched_orig_sid = raw_char_ids
                .get(u16_start)
                .copied()
                .filter(|sid| raw_non_solid_paints.contains_key(sid));
            let key = (
                serde_json::to_string(&run.style).unwrap_or_default(),
                matched_orig_sid,
            );
            let sid = *style_key_to_id.entry(key).or_insert_with(|| {
                let assigned = next_id;
                next_id += 1;
                style_entries.push((assigned, &run.style, matched_orig_sid));
                assigned
            });
            for slot in char_ids.iter_mut().take(u16_end).skip(u16_start) {
                *slot = sid;
            }
        }

        let default_paints = text_default_paints(doc, node)?;
        // A span inherits when it matches `default_style` (matching `run_own_color`) or when the
        // node default is a single visible, opaque Normal solid paint of the same colour/token.
        let default_style_paint = text_color_paint(
            doc,
            Some(node),
            text.default_style.color,
            text.default_style.color_token.as_deref(),
        )?;
        let default_style_solid = solid_parts(default_style_paint.as_ref());
        let default_solid = match default_paints.as_slice() {
            [paint]
                if paint.visible
                    && (paint.opacity - 1.0).abs() <= 1e-6
                    && paint.blend_mode == BlendMode::Normal =>
            {
                solid_parts(Some(paint))
            }
            _ => None,
        };
        let mut override_table = Vec::with_capacity(style_entries.len());
        for (sid, style, matched_orig_sid) in style_entries {
            let mut ov = BTreeMap::new();
            ov.insert("styleID".to_owned(), KiwiValue::Uint(sid));
            ov.insert("fontName".to_owned(), font_name_to_kiwi(&style.font));
            ov.insert("fontSize".to_owned(), KiwiValue::Float(style.font_size));
            ov.insert(
                "lineHeight".to_owned(),
                line_height_to_kiwi(style.line_height),
            );
            ov.insert(
                "letterSpacing".to_owned(),
                letter_spacing_to_kiwi(style.letter_spacing),
            );
            if style.text_case != TextCase::Original {
                ov.insert(
                    "textCase".to_owned(),
                    KiwiValue::enum_named(text_case_to_wire(style.text_case)),
                );
            }
            if style.decoration != TextDecoration::None {
                ov.insert(
                    "textDecoration".to_owned(),
                    KiwiValue::enum_named(text_decoration_to_wire(style.decoration)),
                );
            }
            let span_paint =
                text_color_paint(doc, Some(node), style.color, style.color_token.as_deref())?;
            let span_solid = solid_parts(span_paint.as_ref());
            let span_color = span_solid.map(|(color, _)| color);
            let inherits_node_paint = [default_style_solid, default_solid]
                .into_iter()
                .flatten()
                .any(|default| {
                    span_solid
                        .is_some_and(|span| same_text_paint(doc, span, default, resolve_var_guid))
                });
            let solid_kiwi = span_paint
                .as_ref()
                .map(|paint| paint_to_kiwi(paint, schema, resolve_var_guid, sha256_to_wire))
                .transpose()?;
            if let Some(orig_sid) = matched_orig_sid
                && let Some(preserved_paints) = raw_non_solid_paints.get(&orig_sid)
            {
                let mut merged = Vec::with_capacity(preserved_paints.len() + 1);
                let orig_had_solid = preserved_paints.iter().any(|(is_solid, _)| *is_solid);
                if orig_had_solid {
                    let mut updated_solid = false;
                    for (index, (is_solid, val)) in preserved_paints.iter().enumerate() {
                        if *is_solid && !updated_solid {
                            updated_solid = true;
                            let mut preserved_solid = val.clone();
                            if let Some(color) = span_color
                                && let KiwiValue::Object(pm) = &mut preserved_solid
                            {
                                let has_token = style.color_token.is_some();
                                let (color, opacity) = solid_wire_alpha(color, 1.0, has_token);
                                pm.insert("color".to_owned(), color_to_kiwi(color));
                                // Token spans keep raw opacity: the bake replaces the folded alpha with the variable's own colour.
                                if opacity < 1.0 || (index == 0 && !has_token) {
                                    pm.insert("opacity".to_owned(), KiwiValue::Float(opacity));
                                }
                                if let Some(tok) = style.color_token.as_deref()
                                    && let Some((vg, _)) = resolve_var_guid(tok)
                                {
                                    pm.insert(
                                        "colorVar".to_owned(),
                                        make_variable_alias_data(vg, "COLOR"),
                                    );
                                }
                            }
                            merged.push(preserved_solid);
                        } else {
                            merged.push(val.clone());
                        }
                    }
                } else {
                    if let Some(sk) = solid_kiwi
                        && !inherits_node_paint
                    {
                        merged.push(sk);
                    }
                    for (_, val) in preserved_paints {
                        merged.push(val.clone());
                    }
                }
                if !merged.is_empty() {
                    ov.insert("fillPaints".to_owned(), KiwiValue::Array(merged));
                }
            } else if let Some(sk) = solid_kiwi
                && !inherits_node_paint
            {
                ov.insert("fillPaints".to_owned(), KiwiValue::Array(vec![sk]));
            }
            emit_ot_features(&mut ov, &style.opentype_features, schema);
            override_table.push(KiwiValue::Object(ov));
        }

        td.insert(
            "characterStyleIDs".to_owned(),
            KiwiValue::Array(char_ids.into_iter().map(KiwiValue::Uint).collect()),
        );
        td.insert(
            "styleOverrideTable".to_owned(),
            KiwiValue::Array(override_table),
        );
    } else if !raw_non_solid_paints.is_empty()
        && let Some(raw_td) = raw_text_data
        && raw_td.field("characters").and_then(KiwiValue::as_str) == Some(text.content.as_str())
    {
        if !raw_char_ids.is_empty() {
            td.insert(
                "characterStyleIDs".to_owned(),
                KiwiValue::Array(raw_char_ids.into_iter().map(KiwiValue::Uint).collect()),
            );
        }
        if let Some(raw_table) = raw_td
            .field("styleOverrideTable")
            .filter(|v| !matches!(v, KiwiValue::Null))
        {
            let mut table_val = raw_table.clone();
            if let KiwiValue::Array(entries) = &mut table_val {
                for entry in entries {
                    if let KiwiValue::Object(em) = entry
                        && let Some(KiwiValue::Array(paints)) = em.get_mut("fillPaints")
                    {
                        for p in paints {
                            remap_raw_paint_image_hash(p, sha256_to_wire);
                        }
                    }
                }
            }
            td.insert("styleOverrideTable".to_owned(), table_val);
        }
    }

    Ok(KiwiValue::Object(td))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn export_node_text_and_derived(
    nc: &mut BTreeMap<String, KiwiValue>,
    doc: &AkDesignDocument,
    node: &NodeRecord,
    text: &TextData,
    guid: WireGuid,
    text_shaping_unchanged: bool,
    compiled_geom: Option<&CompiledGeometry>,
    preserved: Option<&PreservedFigData>,
    raw_nc: Option<&KiwiValue>,
    font_faces: &BTreeMap<String, FontFaceData>,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &BTreeMap<String, String>,
    blobs: &mut BlobTable<'_>,
    budget: &RequestMemoryBudget,
    nc_res: &mut MemoryReservation,
) -> DesignResult<()> {
    nc.insert(
        "fontSize".to_owned(),
        KiwiValue::Float(text.default_style.font_size),
    );
    nc.insert(
        "fontName".to_owned(),
        font_name_to_kiwi(&text.default_style.font),
    );
    nc.insert(
        "lineHeight".to_owned(),
        line_height_to_kiwi(text.default_style.line_height),
    );
    nc.insert(
        "letterSpacing".to_owned(),
        letter_spacing_to_kiwi(text.default_style.letter_spacing),
    );
    nc.insert(
        "textAlignHorizontal".to_owned(),
        KiwiValue::enum_named(match text.align {
            TextAlign::Left => "LEFT",
            TextAlign::Center => "CENTER",
            TextAlign::Right => "RIGHT",
            TextAlign::Justified => "JUSTIFIED",
        }),
    );
    nc.insert(
        "textAlignVertical".to_owned(),
        KiwiValue::enum_named(match text.align_vertical {
            TextAlignVertical::Top => "TOP",
            TextAlignVertical::Center => "CENTER",
            TextAlignVertical::Bottom => "BOTTOM",
        }),
    );
    match text.auto_resize {
        TextAutoResize::None => {
            nc.insert("textAutoResize".to_owned(), KiwiValue::enum_named("NONE"));
        }
        TextAutoResize::WidthAndHeight => {
            nc.insert(
                "textAutoResize".to_owned(),
                KiwiValue::enum_named("WIDTH_AND_HEIGHT"),
            );
        }
        TextAutoResize::Height => {
            nc.insert("textAutoResize".to_owned(), KiwiValue::enum_named("HEIGHT"));
        }
        TextAutoResize::Truncate => {
            nc.insert("textAutoResize".to_owned(), KiwiValue::enum_named("NONE"));
            nc.insert("textTruncation".to_owned(), KiwiValue::enum_named("ENDING"));
        }
    }
    if text.default_style.text_case != TextCase::Original {
        nc.insert(
            "textCase".to_owned(),
            KiwiValue::enum_named(text_case_to_wire(text.default_style.text_case)),
        );
    }
    if text.default_style.decoration != TextDecoration::None {
        nc.insert(
            "textDecoration".to_owned(),
            KiwiValue::enum_named(text_decoration_to_wire(text.default_style.decoration)),
        );
    }
    if text.paragraph_spacing != 0.0 {
        nc.insert(
            "paragraphSpacing".to_owned(),
            KiwiValue::Float(text.paragraph_spacing),
        );
    }
    if text.paragraph_indent != 0.0 {
        nc.insert(
            "paragraphIndent".to_owned(),
            KiwiValue::Float(text.paragraph_indent),
        );
    }
    if let Some(ml) = text.max_lines {
        nc.insert("maxLines".to_owned(), KiwiValue::Int(ml as i32));
    }
    emit_ot_features(nc, &text.default_style.opentype_features, schema);
    let raw_text_data = raw_nc.and_then(|raw| raw.field("textData"));
    nc.insert(
        "textData".to_owned(),
        build_text_data_kiwi(
            doc,
            node,
            text,
            schema,
            resolve_var_guid,
            sha256_to_wire,
            raw_text_data,
        )?,
    );

    // Reuse preserved derivedTextData verbatim when text shaping is unchanged; otherwise consume PreparedRenderData.
    let mut preserved_derived = None;
    if text_shaping_unchanged {
        if let Some(snap) = preserved
            .and_then(|p| p.derived_text.get(&guid))
            .filter(|snap| !snap.raw_kiwi_bytes.is_empty())
        {
            match decode_message_exact_with_budget(
                schema,
                "DerivedTextData",
                &snap.raw_kiwi_bytes,
                budget,
            ) {
                Ok((dt_val, dt_res)) => {
                    nc_res.absorb(dt_res);
                    preserved_derived = Some(dt_val);
                }
                Err(err @ DesignError::LimitExceeded { .. }) => return Err(err),
                Err(_) => {}
            }
        }
        if preserved_derived.is_none()
            && let Some(raw_dt) = raw_nc
                .and_then(|raw| raw.field("derivedTextData"))
                .filter(|v| !matches!(v, KiwiValue::Null))
        {
            reserve_kiwi_entry("derivedTextData", raw_dt, budget, nc_res)?;
            preserved_derived = Some(raw_dt.clone());
        }
    }
    if let Some(dt_val) = preserved_derived {
        nc.insert("derivedTextData".to_owned(), dt_val);
    } else if let Some(shaped) = compiled_geom.and_then(|g| g.derived_text.as_ref()) {
        let char_style_ids: Vec<u32> = nc
            .get("textData")
            .and_then(|td| td.field("characterStyleIDs"))
            .and_then(KiwiValue::as_array)
            .map(|ids| ids.iter().map(|id| id.as_u32().unwrap_or(0)).collect())
            .unwrap_or_default();
        let dt_val =
            build_derived_text_from_shaped(text, &char_style_ids, shaped, font_faces, blobs)?;
        reserve_kiwi_entry("derivedTextData", &dt_val, budget, nc_res)?;
        nc.insert("derivedTextData".to_owned(), dt_val);
    }
    Ok(())
}
