use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, CompiledGeometry, FontFaceData, FontSpec,
    LetterSpacing, LineHeight, ListStyle, NodeRecord, Paint, PaintKind, PreservedFigData,
    TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration, TextGrowth,
    TextStyle, VariableType, WireGuid,
};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue, decode_message_exact_with_budget};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::blob_table::{BlobTable, reserve_kiwi_entry};
use super::derived_text::build_derived_text_from_shaped;
use super::wire_images::WireImages;

use super::paints::{
    extract_raw_override_non_solid_paints, paint_from_kiwi, paint_to_kiwi,
    remap_raw_paint_image_hash, solid_wire_alpha, text_color_paint, text_default_paints,
};
use super::utf::{
    color_to_kiwi, guid_from_kiwi, is_unset_guid, utf8_offset_to_utf16, vector_from_kiwi,
};
use super::variables::make_variable_alias_data;

mod decoration;
mod features;
mod font_axes;
mod font_names;
mod run_styles;

use decoration::read_decoration;
pub(super) use decoration::{emit_decoration, report_decoration_paints};
pub(super) use features::emit_ot_features;
use features::features_over;
pub(super) use font_axes::emit_font_axes;
use font_axes::{FONT_VARIATIONS, read_font_axes};
pub(crate) use font_names::font_style_name;
pub(super) use run_styles::stated_text_runs;
use run_styles::{set_solid_text_paint, text_runs};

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
    read_font_axes(nc, &mut style);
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
    read_decoration(nc, &mut style);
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
    style.opentype_features = features_over(nc, &base.opentype_features);
    style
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

    let runs = td.map_or_else(Vec::new, |td| {
        text_runs(
            td,
            &default_style,
            schema,
            var_guid_to_token,
            wire_to_sha256,
            style_paints,
        )
    });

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
    let truncates = nc.field("textTruncation").and_then(KiwiValue::as_str) == Some("ENDING");
    let auto_resize = match nc.field("textAutoResize").and_then(KiwiValue::as_str) {
        Some("WIDTH_AND_HEIGHT") if truncates => TextAutoResize::TruncateWidthAndHeight,
        Some("WIDTH_AND_HEIGHT") => TextAutoResize::WidthAndHeight,
        Some("HEIGHT") if truncates => TextAutoResize::TruncateHeight,
        Some("HEIGHT") => TextAutoResize::Height,
        _ if truncates => TextAutoResize::Truncate,
        _ => TextAutoResize::None,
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
        no_fill: states_no_fill(nc),
    }
}

/// Whether a text has neither paints nor a style that gives it some.
fn states_no_fill(nc: &KiwiValue) -> bool {
    let paints = nc.field("fillPaints").and_then(KiwiValue::as_array);
    let style = nc
        .field("styleIdForFill")
        .and_then(|style| style.field("guid"));
    let style = style.or_else(|| nc.field("inheritFillStyleID"));
    paints.is_none_or(<[KiwiValue]>::is_empty)
        && style.and_then(guid_from_kiwi).is_none_or(is_unset_guid)
}

/// The font names of a file are those of `faces` where a style does not state its own.
pub(super) type FontFaces = BTreeMap<String, FontFaceData>;

pub(super) fn font_name_to_kiwi(font: &FontSpec, faces: &FontFaces) -> KiwiValue {
    let mut map = BTreeMap::new();
    map.insert("family".to_owned(), KiwiValue::String(font.family.clone()));
    map.insert(
        "style".to_owned(),
        KiwiValue::String(font_style_name(font, faces).name),
    );
    map.insert("postscript".to_owned(), KiwiValue::String(String::new()));
    KiwiValue::Object(map)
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

/// What Figma stores for each line of a text.
pub(super) fn text_lines(content: &str, list_style: ListStyle) -> KiwiValue {
    let line_type = match list_style {
        ListStyle::Ordered => "ORDERED_LIST",
        ListStyle::Unordered => "UNORDERED_LIST",
        ListStyle::None => "PLAIN",
    };
    let line = |at: usize| {
        let fields = [
            ("lineType", KiwiValue::enum_named(line_type)),
            ("styleId", KiwiValue::Int(0)),
            ("indentationLevel", KiwiValue::Int(0)),
            ("sourceDirectionality", KiwiValue::enum_named("AUTO")),
            ("listStartOffset", KiwiValue::Int(0)),
            (
                "isFirstLineOfList",
                KiwiValue::Bool(at == 0 && list_style != ListStyle::None),
            ),
        ];
        KiwiValue::Object(fields.map(|(name, value)| (name.to_owned(), value)).into())
    };
    KiwiValue::Array((0..content.split('\n').count()).map(line).collect())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_text_data_kiwi(
    doc: &AkDesignDocument,
    node: &NodeRecord,
    text: &TextData,
    schema: &KiwiSchema,
    resolve_var_guid: &dyn Fn(&str) -> Option<(WireGuid, VariableType)>,
    sha256_to_wire: &WireImages,
    font_faces: &FontFaces,
    raw_text_data: Option<&KiwiValue>,
) -> DesignResult<KiwiValue> {
    let mut td = BTreeMap::new();
    td.insert(
        "characters".to_owned(),
        KiwiValue::String(text.content.clone()),
    );

    td.insert(
        "lines".to_owned(),
        text_lines(&text.content, text.list_style),
    );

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
        let mut text_fields = BTreeMap::new();
        let text_features = &text.default_style.opentype_features;
        emit_ot_features(&mut text_fields, text_features, schema, |_| false)?;
        emit_font_axes(
            &mut text_fields,
            &text.default_style,
            font_faces,
            None,
            false,
        )?;
        emit_decoration(&mut text_fields, &text.default_style, |_| false);
        let mut override_table = Vec::with_capacity(style_entries.len());
        for (sid, style, matched_orig_sid) in style_entries {
            let mut ov = BTreeMap::new();
            ov.insert("styleID".to_owned(), KiwiValue::Uint(sid));
            ov.insert(
                "fontName".to_owned(),
                font_name_to_kiwi(&style.font, font_faces),
            );
            let has_axes = text_fields.contains_key(FONT_VARIATIONS);
            emit_font_axes(&mut ov, style, font_faces, None, has_axes)?;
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
            emit_decoration(&mut ov, style, |field| text_fields.contains_key(field));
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
            // A run says so where it leaves out a feature of the whole text.
            emit_ot_features(&mut ov, &style.opentype_features, schema, |field| {
                text_fields.contains_key(field)
            })?;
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

/// The rules by which Figma lays out a new text; a text without them gets old ones, which round no line height and
/// know no trim. All 3,254 texts of umcode and vesuvite have these. An imported text keeps its own.
const LAYOUT_VERSIONS: [(&str, u32); 3] = [
    ("textUserLayoutVersion", 5),
    ("textExplicitLayoutVersion", 1),
    ("textBidiVersion", 1),
];

fn in_text(node: &NodeRecord, err: DesignError) -> DesignError {
    match err {
        DesignError::Validation(message) => {
            DesignError::Validation(format!("text `{}`: {message}", node.id.as_str()))
        }
        other => other,
    }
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
    sha256_to_wire: &WireImages,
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
        font_name_to_kiwi(&text.default_style.font, font_faces),
    );
    emit_font_axes(nc, &text.default_style, font_faces, raw_nc, false)
        .map_err(|err| in_text(node, err))?;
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
    nc.insert(
        "textAutoResize".to_owned(),
        KiwiValue::enum_named(match text.auto_resize.growth() {
            TextGrowth::None => "NONE",
            TextGrowth::WidthAndHeight => "WIDTH_AND_HEIGHT",
            TextGrowth::Height => "HEIGHT",
        }),
    );
    if text.auto_resize.truncates() {
        nc.insert("textTruncation".to_owned(), KiwiValue::enum_named("ENDING"));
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
    emit_decoration(nc, &text.default_style, |field| {
        raw_nc.is_some_and(|raw| raw.field(field).is_some())
    });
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
    emit_ot_features(nc, &text.default_style.opentype_features, schema, |field| {
        raw_nc.is_some_and(|raw| raw.field(field).is_some())
    })
    .map_err(|err| in_text(node, err))?;
    if raw_nc.is_none() {
        let known = LAYOUT_VERSIONS
            .into_iter()
            .filter(|(field, _)| schema.field_of("NodeChange", field).is_some());
        for (field, version) in known {
            nc.insert(field.to_owned(), KiwiValue::Uint(version));
        }
    }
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
            font_faces,
            raw_text_data,
        )
        .map_err(|err| in_text(node, err))?,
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
        let size = nc.get("size").and_then(vector_from_kiwi);
        let dt_val = build_derived_text_from_shaped(
            text,
            &char_style_ids,
            shaped,
            size.unwrap_or((node.width, node.height)),
            font_faces,
            blobs,
        )?;
        reserve_kiwi_entry("derivedTextData", &dt_val, budget, nc_res)?;
        nc.insert("derivedTextData".to_owned(), dt_val);
    }
    Ok(())
}
