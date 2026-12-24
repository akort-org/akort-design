//! `LayerVisualOverride` values of `symbolOverrides` rows.

use std::collections::BTreeMap;

use crate::ir::{
    Effect, LayerOverride, LayerVisualOverride, MaskKind, PROGRESSIVE_APPROXIMATED,
    PROGRESSIVE_APPROXIMATED_MESSAGE, StatedEntries, VisualField, WireGuid, binding_key,
};
use crate::kiwi::convert::asset_refs::record_absent_library_style;
use crate::kiwi::convert::import_pass::ImportPurpose;
use crate::kiwi::convert::node_import::NodeProjectionCtx;
use crate::kiwi::convert::paints::effect_for;
use crate::kiwi::convert::text::{LAYOUT_VERSIONS, lists, text_decoration_from_wire};
use crate::kiwi::convert::utf::{
    blend_mode_from_wire, guid_from_kiwi, is_unset_guid, stroke_align_from_wire,
    stroke_cap_from_wire,
};
use crate::kiwi::convert::variables::{extract_alias_guid, variable_field_to_ir};
use crate::kiwi::schema_table::KiwiValue as K;

use super::{arr, vguid};

const IGNORED: &str = "InstanceOverrideFieldIgnored";
const IGNORED_MESSAGE: &str = "an instance overrides a visual property of a nested layer that an editable import does not model; the original data is kept for export, but previews show the component's value";
const UNRESOLVED: &str = "InstanceOverrideStyleUnresolved";
const UNRESOLVED_MESSAGE: &str = "an instance gives a nested layer a library style that cannot be resolved in the file; the layer keeps the style of its component";

const TEXT_IGNORED: &str = "InstanceOverrideTextStyleIgnored";
const TEXT_IGNORED_MESSAGE: &str = "an instance states OpenType features, font axes, the look of an underline or a trim for a nested text; the original data is kept for export, but a text that is laid out again follows its component";
/// Text properties that an override cannot hold; the fields of OpenType features start with [`FEATURE_FIELDS`].
const TEXT_FIELDS: [&str; 9] = [
    "leadingTrim",
    "fontVariations",
    "toggledOnOTFeatures",
    "toggledOffOTFeatures",
    "textDecorationStyle",
    "textDecorationThickness",
    "textUnderlineOffset",
    "textDecorationFillPaints",
    "textDecorationSkipInk",
];
const FEATURE_FIELDS: &str = "fontVariant";

/// Code and message of a diagnostic, and whether a row gives reason for it.
type RowCheck = (&'static str, &'static str, fn(&K) -> bool);

/// Text properties that the language has no word for, and whether a row states something else than what a text without
/// them has.
const WORDLESS: [RowCheck; 4] = [
    (lists::LINE_IGNORED, lists::LINE_IGNORED_MESSAGE, |row| {
        row.field("textData").is_some_and(lists::says_more)
    }),
    (
        "InstanceOverrideLinkIgnored",
        "an instance gives a nested text another link; the original data is kept for export, but the language has no word for links",
        |row| row.field("hyperlink").is_some(),
    ),
    (
        "InstanceOverrideOpticalSizeIgnored",
        "an instance detaches the optical size of a nested text from its font size; the original data is kept for export, but the language has no word for it",
        |row| {
            let detached = row.field("detachOpticalSizeFromFontSize");
            detached.and_then(K::as_bool) == Some(true)
        },
    ),
    (
        "InstanceOverrideLayoutVersionIgnored",
        "an instance keeps a nested text in an older text layout of Figma; the original data is kept for export, but a text that is laid out again gets today's",
        |row| {
            LAYOUT_VERSIONS.iter().any(|(field, today)| {
                let stated = row.field(field).and_then(K::as_u32);
                stated.is_some_and(|stated| stated != *today)
            })
        },
    ),
];

fn states_ignored_text_style(row: &K) -> bool {
    let is_ignored =
        |key: &String| key.starts_with(FEATURE_FIELDS) || TEXT_FIELDS.contains(&key.as_str());
    row.as_object()
        .is_some_and(|fields| fields.keys().any(is_ignored))
}

/// Where a row names a style, and which of its fields hold the value cached from that style.
struct StyleSlot {
    modern: &'static str,
    legacy: &'static str,
    values: &'static [&'static str],
    field: fn(Option<Box<str>>) -> VisualField,
}

const FILL: StyleSlot = StyleSlot {
    modern: "styleIdForFill",
    legacy: "inheritFillStyleID",
    values: &["fillPaints"],
    field: VisualField::FillStyle,
};
const STROKE: StyleSlot = StyleSlot {
    modern: "styleIdForStrokeFill",
    legacy: "inheritFillStyleIDForStroke",
    values: &["strokePaints"],
    field: VisualField::StrokeStyle,
};
const TEXT: StyleSlot = StyleSlot {
    modern: "styleIdForText",
    legacy: "inheritTextStyleID",
    values: &["fontSize", "fontName"],
    field: VisualField::TextStyle,
};
const EFFECT: StyleSlot = StyleSlot {
    modern: "styleIdForEffect",
    legacy: "inheritEffectStyleID",
    values: &["effects"],
    field: VisualField::EffectStyle,
};

enum StyleRef {
    Named(Box<str>),
    Detached,
    /// A style stated by its library key alone; a render-only import has linked those in the file.
    Library,
}

/// Reads the visual fields stated on `row`, which lands on node `target`.
///
/// An editable import has no place for them, so it reports each one and returns `None`.
pub(super) fn visual_from_row(
    row: &K,
    target: WireGuid,
    ctx: &NodeProjectionCtx<'_>,
) -> Option<Box<LayerVisualOverride>> {
    if states_ignored_text_style(row) {
        let node = target.to_string();
        let mut diagnostics = ctx.diagnostics.borrow_mut();
        diagnostics.record(TEXT_IGNORED, TEXT_IGNORED_MESSAGE, Some(&node));
    }
    for (code, message, states) in WORDLESS {
        if states(row) {
            let node = target.to_string();
            let mut diagnostics = ctx.diagnostics.borrow_mut();
            diagnostics.record(code, message, Some(&node));
        }
    }
    let fields = stated_visual(row, target, ctx);
    if fields.is_empty() {
        return None;
    }
    match ctx.purpose {
        ImportPurpose::RenderOnly => Some(Box::new(LayerVisualOverride::new(fields))),
        ImportPurpose::Editable => {
            let node = target.to_string();
            let mut diagnostics = ctx.diagnostics.borrow_mut();
            for _ in &fields {
                diagnostics.record(IGNORED, IGNORED_MESSAGE, Some(&node));
            }
            None
        }
    }
}

fn stated_visual(row: &K, target: WireGuid, ctx: &NodeProjectionCtx<'_>) -> Vec<VisualField> {
    let style = |slot: &StyleSlot| style_field(row, slot, target, ctx);
    let label = |key: &str| row.field(key).and_then(K::as_str);
    let flag = |key: &str| row.field(key).and_then(K::as_bool);

    let effects = arr(row, "effects").map(|list| {
        let effects: Box<[Effect]> = list
            .iter()
            .map(|effect| {
                let (effect, is_approximated) = effect_for(effect, ctx.schema, ctx.purpose);
                if is_approximated {
                    let (code, message) =
                        (PROGRESSIVE_APPROXIMATED, PROGRESSIVE_APPROXIMATED_MESSAGE);
                    let mut diagnostics = ctx.diagnostics.borrow_mut();
                    diagnostics.record(code, message, Some(&target.to_string()));
                }
                effect
            })
            .collect();
        VisualField::Effects(effects)
    });
    // Stated effects already detach the style, so only a name adds something to them.
    let effect_style = style(&EFFECT)
        .filter(|field| effects.is_none() || *field != VisualField::EffectStyle(None));
    let dashes = arr(row, "dashPattern").map(|list| {
        let dashes: Box<[f32]> = list.iter().filter_map(finite_float).collect();
        VisualField::DashPattern(dashes)
    });

    [
        style(&FILL),
        style(&STROKE),
        style(&TEXT),
        effects,
        effect_style,
        radii_field(row),
        borders_field(row),
        label("strokeAlign").map(|v| VisualField::StrokeAlign(stroke_align_from_wire(Some(v)))),
        label("strokeCap").map(|v| VisualField::StrokeCap(stroke_cap_from_wire(Some(v)))),
        dashes,
        flag("frameMaskDisabled").map(|disabled| VisualField::ClipsContent(!disabled)),
        label("blendMode").map(|v| VisualField::BlendMode(blend_mode_from_wire(v))),
        mask_field(flag("mask"), label("maskType")),
        label("textDecoration")
            .map(|v| VisualField::TextDecoration(text_decoration_from_wire(Some(v)))),
        entries_field(stated_bindings(row, ctx), VisualField::Bindings),
        entries_field(stated_modes(row, ctx), VisualField::PinnedModes),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The name an import gives to a style, collection or variable; its GUID when the file has no record of it.
fn name_of(guid: WireGuid, names: &BTreeMap<WireGuid, String>) -> Box<str> {
    names
        .get(&guid)
        .map_or_else(|| guid.to_string().into(), |name| name.as_str().into())
}

fn style_ref(row: &K, slot: &StyleSlot, names: &BTreeMap<WireGuid, String>) -> Option<StyleRef> {
    let modern = row.field(slot.modern);
    let guid = modern
        .and_then(|id| id.field("guid"))
        .and_then(guid_from_kiwi)
        .or_else(|| {
            let legacy = row.field(slot.legacy).and_then(guid_from_kiwi);
            // An unset legacy GUID next to a library reference does not detach the style.
            legacy.filter(|guid| modern.is_none() || !is_unset_guid(*guid))
        });
    match guid {
        Some(guid) if is_unset_guid(guid) => Some(StyleRef::Detached),
        Some(guid) => Some(StyleRef::Named(name_of(guid, names))),
        None => modern.map(|_| StyleRef::Library),
    }
}

fn style_field(
    row: &K,
    slot: &StyleSlot,
    target: WireGuid,
    ctx: &NodeProjectionCtx<'_>,
) -> Option<VisualField> {
    match style_ref(row, slot, ctx.style_guid_to_name)? {
        StyleRef::Named(name) => Some((slot.field)(Some(name))),
        StyleRef::Detached => Some((slot.field)(None)),
        StyleRef::Library if ctx.purpose == ImportPurpose::Editable => {
            let node = target.to_string();
            let mut diagnostics = ctx.diagnostics.borrow_mut();
            diagnostics.record(IGNORED, IGNORED_MESSAGE, Some(&node));
            None
        }
        StyleRef::Library if slot.values.iter().any(|value| row.field(value).is_some()) => {
            record_absent_library_style(&target.to_string(), ctx);
            let detached = (slot.field)(None);
            // Stated effects and empty paint lists detach the old style by themselves.
            let detaches_itself = match detached {
                VisualField::EffectStyle(_) => true,
                VisualField::TextStyle(_) => false,
                _ => slot
                    .values
                    .iter()
                    .all(|value| arr(row, value).is_none_or(<[K]>::is_empty)),
            };
            (!detaches_itself).then_some(detached)
        }
        StyleRef::Library => {
            ctx.diagnostics.borrow_mut().record(
                UNRESOLVED,
                UNRESOLVED_MESSAGE,
                Some(&target.to_string()),
            );
            None
        }
    }
}

fn finite_float(value: &K) -> Option<f32> {
    value.as_f32().filter(|v| v.is_finite())
}

/// A flag and four numbers of `row`, and whether any of them is stated.
fn group(row: &K, flag: &str, numbers: [&str; 4]) -> (Option<bool>, [Option<f32>; 4], bool) {
    let independent = row.field(flag).and_then(K::as_bool);
    let numbers = numbers.map(|key| row.field(key).and_then(finite_float));
    let stated = independent.is_some() || numbers.iter().any(Option::is_some);
    (independent, numbers, stated)
}

fn radii_field(row: &K) -> Option<VisualField> {
    let uniform = row.field("cornerRadius").and_then(finite_float);
    let (independent, corners, stated) = group(
        row,
        "rectangleCornerRadiiIndependent",
        [
            "rectangleTopLeftCornerRadius",
            "rectangleTopRightCornerRadius",
            "rectangleBottomRightCornerRadius",
            "rectangleBottomLeftCornerRadius",
        ],
    );
    (stated || uniform.is_some()).then(|| VisualField::corner_radii(independent, uniform, corners))
}

fn borders_field(row: &K) -> Option<VisualField> {
    let (independent, sides, stated) = group(
        row,
        "borderStrokeWeightsIndependent",
        [
            "borderTopWeight",
            "borderRightWeight",
            "borderBottomWeight",
            "borderLeftWeight",
        ],
    );
    stated.then(|| VisualField::border_weights(independent, sides))
}

fn mask_field(is_mask: Option<bool>, kind: Option<&str>) -> Option<VisualField> {
    let kind = kind.map(|kind| match kind {
        "OUTLINE" => MaskKind::Vector,
        "LUMINANCE" => MaskKind::Luminance,
        _ => MaskKind::Alpha,
    });
    (is_mask.is_some() || kind.is_some()).then_some(VisualField::Mask { is_mask, kind })
}

/// Stated values by key; a key without a value is taken away from the layer.
type Entries = BTreeMap<Box<str>, Option<Box<str>>>;

fn entries_field(entries: Entries, field: fn(StatedEntries) -> VisualField) -> Option<VisualField> {
    (!entries.is_empty()).then(|| field(entries.into_iter().collect()))
}

fn map_entries<'a>(row: &'a K, map: &str) -> &'a [K] {
    row.field(map)
        .and_then(|map| arr(map, "entries"))
        .unwrap_or_default()
}

fn stated_bindings(row: &K, ctx: &NodeProjectionCtx<'_>) -> Entries {
    let mut out = Entries::new();
    for map in ["variableConsumptionMap", "parameterConsumptionMap"] {
        for entry in map_entries(row, map) {
            let field = entry.field("variableField").and_then(K::as_str);
            // Nothing reads a key that is not a known binding, such as `VARIANT_PROPERTIES`.
            let Some(key) = field
                .map(variable_field_to_ir)
                .filter(|key| binding_key(key).is_some())
            else {
                continue;
            };
            let variable = entry
                .field("variableData")
                .and_then(extract_alias_guid)
                .filter(|guid| !is_unset_guid(*guid));
            let token = variable.map(|guid| name_of(guid, ctx.var_guid_to_token));
            out.insert(key.into(), token);
        }
    }
    out
}

fn stated_modes(row: &K, ctx: &NodeProjectionCtx<'_>) -> Entries {
    let mut out = Entries::new();
    for entry in map_entries(row, "variableModeBySetMap") {
        let set = entry.field("variableSetID").and_then(|id| id.field("guid"));
        let Some(set) = set.and_then(guid_from_kiwi) else {
            continue;
        };
        let mode = entry.field("variableModeID").and_then(vguid).map(|mode| {
            ctx.mode_guid_to_id
                .get(&(set, mode))
                .map_or_else(|| mode.to_string().into(), |id| id.as_str().into())
        });
        out.insert(name_of(set, ctx.col_guid_to_name), mode);
    }
    out
}

/// Joins what one row states in both groups; a row with only visual fields still gives an override.
pub(super) fn merge_visual(
    layer: Option<LayerOverride>,
    visual: Option<Box<LayerVisualOverride>>,
) -> Option<LayerOverride> {
    if visual.is_none() {
        return layer;
    }
    Some(LayerOverride {
        visual,
        ..layer.unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::ir::{
        BlendMode, EffectKind, ImportDiagnosticSummary, ImportDiagnostics, StrokeAlign, StrokeCap,
        TextDecoration,
    };
    use crate::kiwi::convert::absent_refs::AbsentRefs;
    use crate::kiwi::convert::override_paths::OverridePathIndex;
    use crate::kiwi::convert::utf::guid_to_kiwi;
    use crate::kiwi::schema_table::try_default_fig_schema;

    const NOTHING: [VisualField; 0] = [];
    const TARGET: WireGuid = guid(11);
    const UNSET: WireGuid = WireGuid {
        session_id: u32::MAX,
        local_id: u32::MAX,
    };

    const fn guid(local_id: u32) -> WireGuid {
        WireGuid {
            session_id: 1,
            local_id,
        }
    }

    fn obj(fields: Vec<(&str, K)>) -> K {
        K::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    fn style_id(guid: WireGuid) -> K {
        obj(vec![("guid", guid_to_kiwi(guid))])
    }

    fn library_style() -> K {
        let key = ("key", K::String("abc".to_owned()));
        obj(vec![("assetRef", obj(vec![key]))])
    }

    fn floats(values: &[f32]) -> K {
        K::Array(values.iter().copied().map(K::Float).collect())
    }

    fn effect(kind: &str) -> K {
        let radius = ("radius", K::Float(4.0));
        obj(vec![("type", K::enum_named(kind)), radius])
    }

    fn entries(list: Vec<K>) -> K {
        obj(vec![("entries", K::Array(list))])
    }

    fn binding(field: &str, variable: Option<WireGuid>) -> K {
        let mut entry = vec![("variableField", K::enum_named(field))];
        if let Some(guid) = variable {
            let value = obj(vec![("alias", style_id(guid))]);
            entry.push(("variableData", obj(vec![("value", value)])));
        }
        obj(entry)
    }

    fn mode(set: WireGuid, mode: Option<WireGuid>) -> K {
        let mut entry = vec![("variableSetID", style_id(set))];
        entry.extend(mode.map(|mode| ("variableModeID", guid_to_kiwi(mode))));
        obj(entry)
    }

    fn names(list: &[(&str, Option<&str>)]) -> StatedEntries {
        list.iter()
            .map(|(key, value)| ((*key).into(), value.map(Into::into)))
            .collect()
    }

    /// Reads a row in a file with style 20, variable 30 and collection 40 with mode 41.
    fn read(
        purpose: ImportPurpose,
        fields: Vec<(&str, K)>,
    ) -> (Option<Box<LayerVisualOverride>>, ImportDiagnostics) {
        let styles = BTreeMap::from([(guid(20), "ink".to_owned())]);
        let tokens = BTreeMap::from([(guid(30), "Theme/size".to_owned())]);
        let collections = BTreeMap::from([(guid(40), "Theme".to_owned())]);
        let modes = BTreeMap::from([((guid(40), guid(41)), "Dark".to_owned())]);
        let diagnostics = RefCell::default();
        let ctx = NodeProjectionCtx {
            schema: try_default_fig_schema().expect("schema"),
            guid_to_node_id: &BTreeMap::new(),
            col_guid_to_name: &collections,
            mode_guid_to_id: &modes,
            var_guid_to_token: &tokens,
            style_guid_to_name: &styles,
            wire_to_sha256: &BTreeMap::new(),
            grid_parent_row_index: &BTreeMap::new(),
            grid_parent_col_index: &BTreeMap::new(),
            prop_def_to_canonical: &BTreeMap::new(),
            max_prop_entries: 100,
            max_nesting_depth: 32,
            cumulative_prop_entries: Cell::new(0),
            override_paths: &OverridePathIndex::default(),
            absent_refs: &AbsentRefs::inactive(),
            purpose,
            style_paints: &BTreeMap::new(),
            diagnostics: &diagnostics,
        };
        let visual = visual_from_row(&obj(fields), TARGET, &ctx);
        let found = diagnostics.borrow().clone();
        (visual, found)
    }

    /// The fields a render-only import reads; the row must not be reported.
    fn stated(fields: Vec<(&str, K)>) -> Vec<VisualField> {
        let (visual, diagnostics) = read(ImportPurpose::RenderOnly, fields);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        visual.map_or_else(Vec::new, |visual| visual.fields().to_vec())
    }

    #[test]
    fn a_text_field_without_a_word_is_reported_only_where_it_says_something() {
        let found = |field: &str, value: K| -> Vec<&str> {
            let row = K::Object([(field.to_owned(), value)].into());
            let states = WORDLESS.iter().filter(|(.., states)| states(&row));
            states.map(|(code, ..)| *code).collect()
        };
        let link = K::Object([("url".to_owned(), K::String("https://a.b".into()))].into());
        assert_eq!(found("hyperlink", link), ["InstanceOverrideLinkIgnored"]);
        let detach = "detachOpticalSizeFromFontSize";
        let code = "InstanceOverrideOpticalSizeIgnored";
        assert_eq!(found(detach, K::Bool(true)), [code]);
        assert!(found(detach, K::Bool(false)).is_empty());
        let code = "InstanceOverrideLayoutVersionIgnored";
        assert_eq!(found("textUserLayoutVersion", K::Uint(4)), [code]);
        assert!(found("textUserLayoutVersion", K::Uint(5)).is_empty());
    }

    #[test]
    fn styles_are_named_detached_or_left_unstated() {
        for slot in [&FILL, &STROKE, &TEXT, &EFFECT] {
            let named = |name: &str| vec![(slot.field)(Some(name.into()))];
            let detached = vec![(slot.field)(None)];
            let (modern, legacy) = (slot.modern, slot.legacy);
            assert_eq!(stated(vec![(modern, style_id(guid(20)))]), named("ink"));
            assert_eq!(stated(vec![(legacy, guid_to_kiwi(guid(20)))]), named("ink"));
            assert_eq!(stated(vec![(modern, style_id(guid(21)))]), named("1:21"));
            assert_eq!(stated(vec![(modern, style_id(UNSET))]), detached);
            assert_eq!(stated(vec![(legacy, guid_to_kiwi(UNSET))]), detached);
            let both = vec![(modern, style_id(UNSET)), (legacy, guid_to_kiwi(guid(20)))];
            assert_eq!(stated(both), detached);
        }
        assert_eq!(stated(vec![]), NOTHING);
    }

    #[test]
    fn a_library_style_counts_only_through_its_cached_value() {
        for slot in [&FILL, &STROKE, &TEXT, &EFFECT] {
            let row = vec![
                (slot.modern, library_style()),
                (slot.legacy, guid_to_kiwi(UNSET)),
            ];
            let (visual, diagnostics) = read(ImportPurpose::RenderOnly, row.clone());
            assert_eq!(visual, None);
            let entry = &diagnostics.entries()[UNRESOLVED];
            let expected = ImportDiagnosticSummary {
                message: UNRESOLVED_MESSAGE.to_owned(),
                count: 1,
                sample_node_ids: vec!["1:11".to_owned()],
            };
            assert_eq!(entry, &expected);
            let (visual, diagnostics) = read(ImportPurpose::Editable, row);
            assert_eq!(visual, None);
            assert_eq!(diagnostics.entries().len(), 1);
            let entry = &diagnostics.entries()[IGNORED];
            assert_eq!(entry.count, 1);
            assert_eq!(entry.sample_node_ids, ["1:11"]);
        }
        let cached = |fields| {
            let (visual, diagnostics) = read(ImportPurpose::RenderOnly, fields);
            assert_eq!(diagnostics.entries().len(), 1);
            let entry = &diagnostics.entries()["LibraryStyleAbsent"];
            assert_eq!(entry.count, 1);
            assert_eq!(entry.sample_node_ids, ["1:11"]);
            visual.map_or_else(Vec::new, |visual| visual.fields().to_vec())
        };
        for (slot, value) in [(&FILL, "fillPaints"), (&STROKE, "strokePaints")] {
            let row = vec![(slot.modern, library_style()), (value, K::Array(vec![]))];
            assert_eq!(cached(row), NOTHING);
            let paint = obj(vec![("type", K::enum_named("SOLID"))]);
            let row = vec![
                (slot.modern, library_style()),
                (slot.legacy, guid_to_kiwi(UNSET)),
                (value, K::Array(vec![paint])),
            ];
            assert_eq!(cached(row), [(slot.field)(None)]);
        }
        let effects = vec![
            (EFFECT.modern, library_style()),
            ("effects", K::Array(vec![])),
        ];
        let cleared = VisualField::Effects(Box::default());
        assert_eq!(cached(effects), [cleared]);
        let font = vec![(TEXT.modern, library_style()), ("fontSize", K::Float(9.0))];
        assert_eq!(cached(font), [VisualField::TextStyle(None)]);
    }

    #[test]
    fn a_text_style_that_no_override_holds_is_reported_once_per_layer() {
        let trim = || ("leadingTrim", K::enum_named("CAP_HEIGHT"));
        let spacing = || ("fontVariantNumericSpacing", K::enum_named("TABULAR"));
        let axes = || ("fontVariations", K::Array(vec![]));
        let skip = || ("textDecorationSkipInk", K::Bool(false));
        for row in [
            vec![trim()],
            vec![spacing()],
            vec![axes()],
            vec![skip()],
            vec![trim(), spacing(), axes(), skip()],
        ] {
            for purpose in [ImportPurpose::RenderOnly, ImportPurpose::Editable] {
                let (visual, diagnostics) = read(purpose, row.clone());
                assert_eq!(visual, None);
                assert_eq!(diagnostics.entries().len(), 1);
                let entry = &diagnostics.entries()[TEXT_IGNORED];
                assert_eq!(entry.count, 1);
                assert_eq!(entry.sample_node_ids, ["1:11"]);
            }
        }
    }

    #[test]
    fn stated_paints_need_no_visual_field() {
        let paints = || K::Array(vec![]);
        let row = vec![("fillPaints", paints()), ("strokePaints", paints())];
        assert_eq!(stated(row), NOTHING);
    }

    #[test]
    fn effects_come_before_their_style() {
        let effects = || ("effects", K::Array(vec![effect("FOREGROUND_BLUR")]));
        let blur = VisualField::Effects(
            [Effect {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKind::LayerBlur { radius: 4.0 },
            }]
            .into(),
        );
        assert_eq!(stated(vec![effects()]), std::slice::from_ref(&blur));
        let detached = vec![effects(), (EFFECT.modern, style_id(UNSET))];
        assert_eq!(stated(detached), std::slice::from_ref(&blur));
        let named = vec![(EFFECT.modern, style_id(guid(20))), effects()];
        let style = VisualField::EffectStyle(Some("ink".into()));
        assert_eq!(stated(named), [blur, style]);
        let cleared = VisualField::Effects(Box::default());
        assert_eq!(stated(vec![("effects", K::Array(vec![]))]), [cleared]);
    }

    #[test]
    fn radii_and_borders_keep_what_is_stated() {
        const NONE: [Option<f32>; 4] = [None; 4];
        let radii = VisualField::corner_radii;
        let borders = VisualField::border_weights;
        let number = |key, value| vec![(key, K::Float(value))];
        assert_eq!(
            stated(number("cornerRadius", 0.0)),
            [radii(None, Some(0.0), NONE)]
        );
        assert_eq!(stated(number("cornerRadius", f32::NAN)), NOTHING);
        for (i, name) in ["TopLeft", "TopRight", "BottomRight", "BottomLeft"]
            .into_iter()
            .enumerate()
        {
            let key = format!("rectangle{name}CornerRadius");
            let mut corners = NONE;
            corners[i] = Some(3.0);
            assert_eq!(
                stated(vec![(key.as_str(), K::Float(3.0))]),
                [radii(None, None, corners)]
            );
        }
        for (i, name) in ["Top", "Right", "Bottom", "Left"].into_iter().enumerate() {
            let key = format!("border{name}Weight");
            let mut sides = NONE;
            sides[i] = Some(3.0);
            assert_eq!(
                stated(vec![(key.as_str(), K::Float(3.0))]),
                [borders(None, sides)]
            );
        }
        for flag in [true, false] {
            let row = vec![
                ("rectangleCornerRadiiIndependent", K::Bool(flag)),
                ("borderStrokeWeightsIndependent", K::Bool(flag)),
            ];
            let expected = [radii(Some(flag), None, NONE), borders(Some(flag), NONE)];
            assert_eq!(stated(row), expected);
        }
    }

    #[test]
    fn single_values_are_read() {
        let cases = [
            (
                ("strokeAlign", K::enum_named("OUTSIDE")),
                VisualField::StrokeAlign(StrokeAlign::Outside),
            ),
            (
                ("strokeCap", K::enum_named("ROUND")),
                VisualField::StrokeCap(StrokeCap::Round),
            ),
            (
                ("dashPattern", floats(&[4.0, f32::INFINITY, 2.0])),
                VisualField::DashPattern([4.0, 2.0].into()),
            ),
            (
                ("dashPattern", floats(&[])),
                VisualField::DashPattern(Box::default()),
            ),
            (
                ("frameMaskDisabled", K::Bool(false)),
                VisualField::ClipsContent(true),
            ),
            (
                ("frameMaskDisabled", K::Bool(true)),
                VisualField::ClipsContent(false),
            ),
            (
                ("blendMode", K::enum_named("MULTIPLY")),
                VisualField::BlendMode(BlendMode::Multiply),
            ),
            (
                ("mask", K::Bool(false)),
                VisualField::Mask {
                    is_mask: Some(false),
                    kind: None,
                },
            ),
            (
                ("maskType", K::enum_named("LUMINANCE")),
                VisualField::Mask {
                    is_mask: None,
                    kind: Some(MaskKind::Luminance),
                },
            ),
            (
                ("textDecoration", K::enum_named("UNDERLINE")),
                VisualField::TextDecoration(TextDecoration::Underline),
            ),
        ];
        for (field, expected) in cases {
            assert_eq!(stated(vec![field]), [expected]);
        }
    }

    #[test]
    fn bindings_bind_unbind_and_the_last_statement_wins() {
        let row = vec![
            (
                "parameterConsumptionMap",
                entries(vec![binding("STACK_SPACING", Some(guid(30)))]),
            ),
            (
                "variableConsumptionMap",
                entries(vec![
                    binding("STACK_SPACING", None),
                    binding("OPACITY", Some(guid(30))),
                    binding("OPACITY", None),
                    binding("WIDTH", Some(UNSET)),
                    binding("RECTANGLE_TOP_LEFT_CORNER_RADIUS", Some(guid(31))),
                    binding("VARIANT_PROPERTIES", Some(guid(30))),
                ]),
            ),
        ];
        let expected = names(&[
            ("gap", Some("Theme/size")),
            ("opacity", None),
            ("top_left_radius", Some("1:31")),
            ("width", None),
        ]);
        assert_eq!(stated(row), [VisualField::Bindings(expected)]);
        let unread = entries(vec![binding("VARIANT_PROPERTIES", None)]);
        assert_eq!(stated(vec![("variableConsumptionMap", unread)]), NOTHING);
    }

    #[test]
    fn modes_are_pinned_and_unpinned_per_collection() {
        let row = |list| vec![("variableModeBySetMap", entries(list))];
        let cases = [
            (mode(guid(40), Some(guid(41))), ("Theme", Some("Dark"))),
            (mode(guid(40), Some(guid(42))), ("Theme", Some("1:42"))),
            (mode(guid(40), Some(UNSET)), ("Theme", None)),
            (mode(guid(43), None), ("1:43", None)),
        ];
        for (entry, expected) in cases {
            let field = VisualField::PinnedModes(names(&[expected]));
            assert_eq!(stated(row(vec![entry])), [field]);
        }
        let twice = vec![mode(guid(40), None), mode(guid(40), Some(guid(41)))];
        let last = VisualField::PinnedModes(names(&[("Theme", Some("Dark"))]));
        assert_eq!(stated(row(twice)), [last]);
    }

    #[test]
    fn an_editable_import_reports_every_field_it_ignores() {
        let row = vec![
            ("styleIdForFill", style_id(guid(20))),
            ("effects", K::Array(vec![])),
            ("cornerRadius", K::Float(2.0)),
            ("rectangleTopLeftCornerRadius", K::Float(2.0)),
        ];
        let (visual, diagnostics) = read(ImportPurpose::Editable, row);
        assert_eq!(visual, None);
        assert_eq!(diagnostics.entries().len(), 1);
        let entry = &diagnostics.entries()[IGNORED];
        assert_eq!(entry.count, 3);
        assert_eq!(entry.sample_node_ids, ["1:11"]);

        let plain = vec![("strokeWeight", K::Float(2.0))];
        let (visual, diagnostics) = read(ImportPurpose::Editable, plain);
        assert_eq!(visual, None);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn merge_visual_keeps_both_groups_and_invents_none() {
        let layer = LayerOverride {
            stroke_weight: Some(2.0),
            ..LayerOverride::default()
        };
        let visual = Box::new(LayerVisualOverride::new(vec![VisualField::FillStyle(None)]));

        assert_eq!(merge_visual(None, None), None);
        assert_eq!(merge_visual(Some(layer.clone()), None), Some(layer.clone()));
        let alone = merge_visual(None, Some(visual.clone())).unwrap();
        assert_eq!(alone.visual.as_ref(), Some(&visual));
        assert_eq!(alone.stroke_weight, None);
        let both = merge_visual(Some(layer), Some(visual.clone())).unwrap();
        assert_eq!(both.stroke_weight, Some(2.0));
        assert_eq!(both.visual, Some(visual));
    }
}
