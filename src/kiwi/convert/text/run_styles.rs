//! Character styles: the ranges of `characterStyleIDs` and the rows of `styleOverrideTable`.
use std::collections::BTreeMap;

use crate::ir::{
    BlendMode, Paint, PaintKind, StoredStyleColor, TextRun, TextRunColor, TextRunOverride,
    TextStyle, WireGuid,
};
use crate::kiwi::convert::node_import::NodeProjectionCtx;
use crate::kiwi::convert::paints::paint_from_kiwi;
use crate::kiwi::convert::utf::{guid_from_kiwi, is_unset_guid, utf16_offset_to_utf8};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue};

use super::decoration::states_look;
use super::features::stated_features;
use super::text_style_from_nc;

const UNRESOLVED: &str = "TextPropertyRunStyleUnresolved";
const UNRESOLVED_MESSAGE: &str = "a text given to an instance uses a character style whose font or paint is not stated beside it and was not looked up; those characters take what is missing from the style of the whole text";
const UNSUPPORTED: &str = "TextPropertyRunPaintUnsupported";
const UNSUPPORTED_MESSAGE: &str = "a text given to an instance paints characters with something other than one plain solid paint; only the color of a first solid paint is used";

fn solid_style_color(paint: &Paint) -> StoredStyleColor {
    let PaintKind::Solid { color, token_ref } = &paint.kind else {
        return StoredStyleColor::default();
    };
    let mut color = *color;
    // `TextStyle` has no opacity, so its colour alpha carries the paint's.
    if paint.opacity != 1.0 {
        color.a = (color.a * paint.opacity).clamp(0.0, 1.0);
    }
    StoredStyleColor {
        color: Some(color),
        color_token: token_ref.clone(),
    }
}

/// Colours `style` with a solid paint; `TextStyle` cannot hold any other kind.
pub(super) fn set_solid_text_paint(style: &mut TextStyle, paint: &Paint) {
    let solid = solid_style_color(paint);
    if solid.color.is_some() {
        style.color = solid.color;
        style.color_token = solid.color_token;
    }
}

/// The paints a row states itself; an empty list states none.
fn inline_paints(entry: &KiwiValue) -> Option<&[KiwiValue]> {
    let paints = entry.field("fillPaints").and_then(KiwiValue::as_array);
    paints.filter(|paints| !paints.is_empty())
}

/// The shared style that `entry` names in `modern` or in the older field `legacy`.
fn style_guid(entry: &KiwiValue, modern: &str, legacy: &str) -> Option<WireGuid> {
    entry
        .field(modern)
        .and_then(|style| style.field("guid"))
        .and_then(guid_from_kiwi)
        .or_else(|| entry.field(legacy).and_then(guid_from_kiwi))
        .filter(|guid| !is_unset_guid(*guid))
}

/// The shared fill style paints of a `styleOverrideTable` row that states no paint itself.
fn run_style_paints<'a>(
    entry: &KiwiValue,
    style_paints: &'a BTreeMap<WireGuid, Vec<Paint>>,
) -> Option<&'a [Paint]> {
    if inline_paints(entry).is_some() {
        return None;
    }
    let guid = style_guid(entry, "styleIdForFill", "inheritFillStyleID")?;
    style_paints.get(&guid).map(Vec::as_slice)
}

/// The rows of `styleOverrideTable` by style id; 0 is the style of the whole text.
pub(in crate::kiwi::convert) fn style_rows(
    td: &KiwiValue,
) -> impl Iterator<Item = (u32, &KiwiValue)> {
    let table = td
        .field("styleOverrideTable")
        .and_then(KiwiValue::as_array)
        .unwrap_or_default();
    table.iter().filter_map(|entry| {
        let id = entry.field("styleID").and_then(KiwiValue::as_u32)?;
        (id != 0).then_some((id, entry))
    })
}

/// Paint override stated by one `styleOverrideTable` row (inline `fillPaints` or shared fill style).
pub(in crate::kiwi::convert) fn row_style_color(
    entry: &KiwiValue,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
    style_paints: Option<&BTreeMap<WireGuid, Vec<Paint>>>,
) -> StoredStyleColor {
    if let Some(first) = inline_paints(entry).and_then(<[KiwiValue]>::first) {
        let converted = paint_from_kiwi(first, schema, var_guid_to_token, wire_to_sha256);
        return solid_style_color(&converted);
    }
    if let Some(first) = style_paints
        .and_then(|paints| run_style_paints(entry, paints))
        .and_then(<[Paint]>::first)
    {
        return solid_style_color(first);
    }
    StoredStyleColor::default()
}

/// Paint overrides of every non-zero `styleOverrideTable` row in an instance text override.
pub(in crate::kiwi::convert) fn stated_style_overrides(
    td: &KiwiValue,
    ctx: &NodeProjectionCtx<'_>,
) -> Vec<(u32, StoredStyleColor)> {
    style_rows(td)
        .map(|(id, entry)| {
            let color = row_style_color(
                entry,
                ctx.schema,
                ctx.var_guid_to_token,
                ctx.wire_to_sha256,
                Some(ctx.style_paints),
            );
            (id, color)
        })
        .collect()
}

/// Byte ranges of the text in `td` that have a style of their own, with its id.
fn styled_ranges(td: &KiwiValue) -> Vec<(u32, usize, usize)> {
    let content = td
        .field("characters")
        .and_then(KiwiValue::as_str)
        .unwrap_or("");
    let ids: Vec<u32> = td
        .field("characterStyleIDs")
        .and_then(KiwiValue::as_array)
        .unwrap_or_default()
        .iter()
        .map(|id| id.as_u32().unwrap_or(0))
        .collect();
    let mut out = Vec::new();
    let mut at = 0_usize;
    for same in ids.chunk_by(|a, b| a == b) {
        let from = at;
        at += same.len();
        if same[0] == 0 {
            continue;
        }
        let start = utf16_offset_to_utf8(content, from);
        let end = utf16_offset_to_utf8(content, at);
        if start < end {
            out.push((same[0], start, end));
        }
    }
    out
}

/// The styled runs of a text with `default_style`; ids without a row give no run.
pub(super) fn text_runs(
    td: &KiwiValue,
    default_style: &TextStyle,
    schema: &KiwiSchema,
    var_guid_to_token: &BTreeMap<WireGuid, String>,
    wire_to_sha256: &BTreeMap<String, String>,
    style_paints: Option<&BTreeMap<WireGuid, Vec<Paint>>>,
) -> Vec<TextRun> {
    let mut styles: BTreeMap<u32, TextStyle> = BTreeMap::new();
    for (id, entry) in style_rows(td) {
        let mut style = text_style_from_nc(
            entry,
            default_style,
            schema,
            var_guid_to_token,
            wire_to_sha256,
        );
        let shared = style_paints.and_then(|paints| run_style_paints(entry, paints));
        if let Some(paint) = shared.and_then(<[Paint]>::first) {
            set_solid_text_paint(&mut style, paint);
        }
        styles.insert(id, style);
    }
    if styles.is_empty() {
        return Vec::new();
    }
    let ranges = styled_ranges(td).into_iter();
    ranges
        .filter_map(|(id, start, end)| {
            let style = styles.get(&id)?.clone();
            Some(TextRun { start, end, style })
        })
        .collect()
}

/// The styled runs of the `TextData` value `td`, which replaces the text of a layer whose style is not known here.
///
/// `node` names the instance in the report of what a run cannot show.
pub(in crate::kiwi::convert) fn stated_text_runs(
    td: &KiwiValue,
    node: Option<&str>,
    ctx: &NodeProjectionCtx<'_>,
) -> Vec<TextRunOverride> {
    let ranges = styled_ranges(td);
    if ranges.is_empty() {
        return Vec::new();
    }
    let styles: BTreeMap<u32, TextRunOverride> = style_rows(td)
        .filter(|(id, _)| ranges.iter().any(|(used, ..)| used == id))
        .map(|(id, entry)| (id, stated_style(entry, node, ctx)))
        .collect();
    let mut out = Vec::with_capacity(ranges.len());
    for (id, start, end) in ranges {
        match styles.get(&id) {
            Some(style) => out.push(TextRunOverride {
                start,
                end,
                ..style.clone()
            }),
            None => report(UNRESOLVED, UNRESOLVED_MESSAGE, node, ctx),
        }
    }
    out
}

fn report(code: &str, message: &str, node: Option<&str>, ctx: &NodeProjectionCtx<'_>) {
    ctx.diagnostics.borrow_mut().record(code, message, node);
}

/// What one row of `styleOverrideTable` states, without a range.
fn stated_style(
    entry: &KiwiValue,
    node: Option<&str>,
    ctx: &NodeProjectionCtx<'_>,
) -> TextRunOverride {
    let (tokens, images) = (ctx.var_guid_to_token, ctx.wire_to_sha256);
    let mut style = text_style_from_nc(entry, &TextStyle::default(), ctx.schema, tokens, images);

    let shared = run_style_paints(entry, ctx.style_paints);
    if let Some(paint) = shared.and_then(<[Paint]>::first) {
        set_solid_text_paint(&mut style, paint);
    }
    let paints: Option<Vec<Paint>> = match inline_paints(entry) {
        Some(paints) => {
            let decode = |paint| paint_from_kiwi(paint, ctx.schema, tokens, images);
            Some(paints.iter().map(decode).collect())
        }
        None => shared.map(<[Paint]>::to_vec),
    };
    let names = |modern: &str, legacy: &str| {
        // A library key alone names a style too, one the file has no record of.
        let library = entry.field(modern).and_then(|id| id.field("assetRef"));
        library.is_some() || style_guid(entry, modern, legacy).is_some()
    };
    let states = |key: &str| entry.field(key).is_some();
    let font_missing =
        names("styleIdForText", "inheritTextStyleID") && !states("fontName") && !states("fontSize");
    let paint_missing = paints.is_none() && names("styleIdForFill", "inheritFillStyleID");
    if font_missing || paint_missing {
        report(UNRESOLVED, UNRESOLVED_MESSAGE, node, ctx);
    }
    if paints.is_some_and(|paints| !is_plain_solid(&paints)) {
        report(UNSUPPORTED, UNSUPPORTED_MESSAGE, node, ctx);
    }

    let finite_size = entry.field("fontSize").and_then(KiwiValue::as_f32);
    let token = style.color_token;
    TextRunOverride {
        start: 0,
        end: 0,
        font_axes: if states("fontName") {
            style.font_axes
        } else {
            BTreeMap::new()
        },
        font: states("fontName").then_some(style.font),
        font_size: finite_size.filter(|size| size.is_finite()),
        line_height: states("lineHeight").then_some(style.line_height),
        letter_spacing: states("letterSpacing").then_some(style.letter_spacing),
        color: style.color.map(|color| TextRunColor { color, token }),
        text_case: states("textCase").then_some(style.text_case),
        decoration: states("textDecoration").then_some(style.decoration),
        decoration_look: states_look(entry).then_some(style.decoration_look),
        opentype_features: stated_features(entry),
    }
}

fn is_plain_solid(paints: &[Paint]) -> bool {
    match paints {
        [paint] => {
            matches!(paint.kind, PaintKind::Solid { .. })
                && paint.visible
                && paint.blend_mode == BlendMode::Normal
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::ir::{ColorRgba, ImportDiagnostics, LineHeight, TextDecoration};
    use crate::kiwi::convert::absent_refs::AbsentRefs;
    use crate::kiwi::convert::import_pass::ImportPurpose;
    use crate::kiwi::convert::override_paths::OverridePathIndex;
    use crate::kiwi::convert::utf::{color_to_kiwi, guid_to_kiwi};
    use crate::kiwi::schema_table::{KiwiValue as K, try_default_fig_schema};

    const LINK: WireGuid = WireGuid {
        session_id: 1,
        local_id: 7,
    };
    const PURPLE: ColorRgba = ColorRgba {
        r: 0.5,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };

    fn obj(fields: Vec<(&str, K)>) -> K {
        K::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    fn solid(color: ColorRgba) -> K {
        let kind = ("type", K::enum_named("SOLID"));
        obj(vec![kind, ("color", color_to_kiwi(color))])
    }

    fn style_id(guid: WireGuid) -> K {
        obj(vec![("guid", guid_to_kiwi(guid))])
    }

    fn row(id: u32, mut fields: Vec<(&str, K)>) -> K {
        fields.push(("styleID", K::Uint(id)));
        obj(fields)
    }

    fn text(characters: &str, ids: &[u32], rows: Vec<K>) -> K {
        obj(vec![
            ("characters", K::String(characters.to_owned())),
            (
                "characterStyleIDs",
                K::Array(ids.iter().copied().map(K::Uint).collect()),
            ),
            ("styleOverrideTable", K::Array(rows)),
        ])
    }

    /// Reads `td` in a file whose fill style `LINK` is purple.
    fn read(td: &K) -> (Vec<TextRunOverride>, ImportDiagnostics) {
        let paint = Paint {
            kind: PaintKind::Solid {
                color: PURPLE,
                token_ref: None,
            },
            ..Paint::default()
        };
        let style_paints = BTreeMap::from([(LINK, vec![paint])]);
        let (names, strings, grids) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        let diagnostics = RefCell::default();
        let ctx = NodeProjectionCtx {
            schema: try_default_fig_schema().expect("schema"),
            guid_to_node_id: &BTreeMap::new(),
            col_guid_to_name: &names,
            mode_guid_to_id: &BTreeMap::new(),
            var_guid_to_token: &names,
            style_guid_to_name: &names,
            wire_to_sha256: &strings,
            grid_parent_row_index: &grids,
            grid_parent_col_index: &grids,
            prop_def_to_canonical: &strings,
            max_prop_entries: 100,
            max_nesting_depth: 32,
            cumulative_prop_entries: Cell::new(0),
            override_paths: &OverridePathIndex::default(),
            absent_refs: &AbsentRefs::inactive(),
            purpose: ImportPurpose::RenderOnly,
            style_paints: &style_paints,
            diagnostics: &diagnostics,
        };
        let runs = stated_text_runs(td, Some("1:2"), &ctx);
        let found = diagnostics.borrow().clone();
        (runs, found)
    }

    #[test]
    fn runs_keep_only_what_their_row_states() {
        let link = row(4, vec![("styleIdForFill", style_id(LINK))]);
        let big = vec![
            ("fontSize", K::Float(20.0)),
            ("textDecoration", K::enum_named("UNDERLINE")),
        ];
        // The emoji takes two UTF-16 units and four bytes.
        let td = text("a\u{1f600}bc", &[0, 4, 4, 9, 0], vec![link, row(9, big)]);
        let (runs, diagnostics) = read(&td);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let purple = TextRunOverride {
            start: 1,
            end: 5,
            color: Some(TextRunColor {
                color: PURPLE,
                token: None,
            }),
            ..TextRunOverride::default()
        };
        let underlined = TextRunOverride {
            start: 5,
            end: 6,
            font_size: Some(20.0),
            decoration: Some(TextDecoration::Underline),
            ..TextRunOverride::default()
        };
        assert_eq!(runs, [purple, underlined]);
    }

    #[test]
    fn a_stated_paint_wins_over_the_style_it_was_cached_from() {
        let ink = ColorRgba::new(0.0, 0.0, 0.2, 1.0);
        let fields = vec![
            ("styleIdForFill", style_id(LINK)),
            ("fillPaints", K::Array(vec![solid(ink)])),
            (
                "lineHeight",
                obj(vec![
                    ("value", K::Float(18.0)),
                    ("units", K::enum_named("PIXELS")),
                ]),
            ),
        ];
        let (runs, diagnostics) = read(&text("ab", &[3, 3], vec![row(3, fields)]));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].color.as_ref().map(|c| c.color), Some(ink));
        assert_eq!(runs[0].line_height, Some(LineHeight::Pixels(18.0)));
        assert_eq!(runs[0].font, None);
    }

    #[test]
    fn what_a_run_cannot_show_is_reported() {
        let unknown = WireGuid::new(1, 8);
        let library = obj(vec![(
            "assetRef",
            obj(vec![("key", K::String("k".into()))]),
        )]);
        let gradient = obj(vec![("type", K::enum_named("GRADIENT_LINEAR"))]);
        let cases = [
            (vec![("styleIdForFill", style_id(unknown))], UNRESOLVED),
            (vec![("styleIdForFill", library.clone())], UNRESOLVED),
            (vec![("styleIdForText", library)], UNRESOLVED),
            (vec![("fillPaints", K::Array(vec![gradient]))], UNSUPPORTED),
            (
                vec![("fillPaints", K::Array(vec![solid(PURPLE), solid(PURPLE)]))],
                UNSUPPORTED,
            ),
        ];
        for (fields, code) in cases {
            let (runs, diagnostics) = read(&text("a", &[1], vec![row(1, fields)]));
            assert_eq!(runs.len(), 1);
            assert_eq!(diagnostics.entries().len(), 1);
            assert_eq!(diagnostics.entries()[code].sample_node_ids, ["1:2"]);
        }
        let (runs, diagnostics) = read(&text("ab", &[1, 2], vec![row(1, vec![])]));
        assert_eq!(runs.len(), 1);
        assert_eq!(diagnostics.entries()[UNRESOLVED].count, 1);
    }

    #[test]
    fn unused_rows_and_unstyled_texts_give_nothing() {
        let unused = row(5, vec![("styleIdForText", style_id(LINK))]);
        for ids in [&[0, 0][..], &[]] {
            let (runs, diagnostics) = read(&text("ab", ids, vec![unused.clone()]));
            assert!(runs.is_empty() && diagnostics.is_empty());
        }
    }
}
