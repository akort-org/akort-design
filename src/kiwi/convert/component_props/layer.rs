//! `LayerOverride` values of `symbolOverrides` rows.

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, Align, EllipseArc, FontSpec, LayerFontOverride, LayerOverride,
    LayerPaddingOverride, LayerSizingOverride, LayerSpacingOverride, LayoutMode, LineHeight,
    LineList, NodeId, NodeKind, NodeRecord, OverrideValue, SizingMode,
};
use crate::kiwi::convert::layout::{
    align_to_child_align_self_wire, sizing_from_wire, sizing_to_wire,
};
use crate::kiwi::convert::text::{
    FontFaces, font_name_to_kiwi, font_style_name, infer_font_weight_and_italic,
    letter_spacing_from_kiwi, letter_spacing_to_kiwi, line_height_from_kiwi, line_height_to_kiwi,
    links, lists, text_box,
};
use crate::kiwi::convert::{export_presets, guides, proportions};
use crate::kiwi::schema_table::{KiwiSchema, KiwiValue as K};
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::with_map;

const TARGET_ENTRY: usize = std::mem::size_of::<(NodeId, LayerTarget)>() + 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    Horizontal,
    Vertical,
}

fn main_axis(mode: LayoutMode) -> Option<Axis> {
    match mode {
        LayoutMode::Horizontal => Some(Axis::Horizontal),
        LayoutMode::Vertical => Some(Axis::Vertical),
        LayoutMode::Grid | LayoutMode::None => None,
    }
}

fn mode_from_wire(mode: Option<&str>) -> LayoutMode {
    match mode {
        Some("HORIZONTAL") => LayoutMode::Horizontal,
        Some("VERTICAL") => LayoutMode::Vertical,
        Some("GRID") => LayoutMode::Grid,
        _ => LayoutMode::None,
    }
}

fn float(v: &K, key: &str) -> Option<f32> {
    v.field(key).and_then(K::as_f32).filter(|v| v.is_finite())
}

fn label<'a>(v: &'a K, key: &str) -> Option<&'a str> {
    v.field(key).and_then(K::as_str)
}

fn stated<T: Default + PartialEq>(group: T) -> Option<T> {
    (group != T::default()).then_some(group)
}

/// Reads the layer fields stated on `row`; `own` and `parent` are the target's wire stack modes.
pub(super) fn layer_from_row(
    row: &K,
    own: Option<&str>,
    parent: Option<&str>,
) -> Option<LayerOverride> {
    let mode = mode_from_wire(label(row, "stackMode").or(own));
    // A row that turns auto layout on gives sizes the target node has no layout to hold.
    let sizing_mode = match main_axis(mode_from_wire(own)) {
        Some(_) => mode,
        None => LayoutMode::None,
    };
    let layer = LayerOverride {
        name: label(row, "name").map(Into::into),
        locked: row.field("locked").and_then(K::as_bool),
        proportions: stated(proportions::from_row(row)),
        clears_guides: false,
        exports: None,
        arc_data: arc_from_row(row),
        stroke_weight: float(row, "strokeWeight"),
        padding: stated(padding_from_row(row)),
        spacing: stated(spacing_from_row(row, mode)),
        sizing: stated(sizing_from_row(row, sizing_mode, mode_from_wire(parent))),
        font: stated(font_from_row(row)),
        text_box: stated(text_box::from_wire(row)),
        link: links::from_wire(row),
        visual: None,
    };
    (!layer.is_empty()).then_some(layer)
}

/// Adds the list that the text of a row states.
pub(super) fn with_list(
    layer: Option<LayerOverride>,
    list: Option<Vec<LineList>>,
) -> Option<LayerOverride> {
    let Some(list) = list else {
        return layer;
    };
    let mut layer = layer.unwrap_or_default();
    layer.text_box.get_or_insert_default().list = Some(list);
    Some(layer)
}

fn arc_from_row(row: &K) -> Option<EllipseArc> {
    let arc = row.field("arcData")?;
    arc.as_object()?;
    let at = |key: &str, default: f32| arc.field(key).and_then(K::as_f32).unwrap_or(default);
    let arc = EllipseArc {
        start_angle: at("startingAngle", 0.0),
        end_angle: at("endingAngle", std::f32::consts::TAU),
        inner_radius: at("innerRadius", 0.0),
    };
    [arc.start_angle, arc.end_angle, arc.inner_radius]
        .iter()
        .all(|v| v.is_finite())
        .then_some(arc)
}

fn padding_from_row(row: &K) -> LayerPaddingOverride {
    let base = float(row, "stackPadding");
    LayerPaddingOverride {
        top: float(row, "stackVerticalPadding").or(base),
        right: float(row, "stackPaddingRight").or(base),
        bottom: float(row, "stackPaddingBottom").or(base),
        left: float(row, "stackHorizontalPadding").or(base),
    }
}

fn spacing_from_row(row: &K, mode: LayoutMode) -> LayerSpacingOverride {
    let grid = |key: &str| {
        (mode == LayoutMode::Grid)
            .then(|| float(row, key))
            .flatten()
    };
    LayerSpacingOverride {
        gap: grid("gridColumnGap").or_else(|| float(row, "stackSpacing")),
        // A NaN here is the wire's "auto", which `float` leaves unstated.
        counter_axis: float(row, "stackCounterSpacing").or_else(|| grid("gridRowGap")),
    }
}

fn sizing_from_row(row: &K, own: LayoutMode, parent: LayoutMode) -> LayerSizingOverride {
    let size = |key: &str| label(row, key).map(|s| sizing_from_wire(Some(s)));
    let own_main = main_axis(own);
    let (mut horizontal, mut vertical) = match own_main {
        Some(Axis::Horizontal) => (size("stackPrimarySizing"), size("stackCounterSizing")),
        Some(Axis::Vertical) => (size("stackCounterSizing"), size("stackPrimarySizing")),
        None => (None, None),
    };
    if let Some(parent_main) = main_axis(parent) {
        let grows = float(row, "stackChildPrimaryGrow").map(|grow| grow > 0.0);
        let stretches = label(row, "stackChildAlignSelf").map(|align| align == "STRETCH");
        let (fills_h, fills_v) = match parent_main {
            Axis::Horizontal => (grows, stretches),
            Axis::Vertical => (stretches, grows),
        };
        for (slot, fills) in [(&mut horizontal, fills_h), (&mut vertical, fills_v)] {
            match fills {
                Some(true) if *slot != Some(SizingMode::Hug) => *slot = Some(SizingMode::Fill),
                // Without a row or column of its own, a target that does not fill is fixed.
                Some(false) if own_main.is_none() => *slot = Some(SizingMode::Fixed),
                _ => {}
            }
        }
    }
    LayerSizingOverride {
        horizontal,
        vertical,
    }
}

fn font_from_row(row: &K) -> LayerFontOverride {
    let part = |key: &str| {
        row.field("fontName")
            .and_then(|name| label(name, key))
            .filter(|s| !s.is_empty())
    };
    let face = part("family").zip(part("style"));
    let looks = face.map(|(_, style)| infer_font_weight_and_italic(style));
    let number = |key: &str| {
        row.field(key)
            .filter(|number| float(number, "value").is_some())
    };
    LayerFontOverride {
        family: face.map(|(family, _)| family.to_owned()),
        style: face.map(|(_, style)| style.to_owned()),
        weight: looks.map(|(weight, _)| weight),
        italic: looks.map(|(_, italic)| italic),
        size: float(row, "fontSize"),
        line_height: number("lineHeight").map(stable_line_height),
        letter_spacing: number("letterSpacing").map(letter_spacing_from_kiwi),
    }
}

/// Percent heights are divided by 100 on export; one pass gives the value that survives this exactly.
fn stable_line_height(wire: &K) -> LineHeight {
    line_height_from_kiwi(&line_height_to_kiwi(line_height_from_kiwi(wire)))
}

/// What writing a layer override needs to know about the node it lands on.
#[derive(Debug, Clone, Default)]
pub(super) struct LayerTarget {
    known: bool,
    own: LayoutMode,
    parent: LayoutMode,
    fills_h: bool,
    fills_v: bool,
    align_self: Option<Align>,
    font: Option<FontSpec>,
    /// The text and its lists, where an override states a list or the text has one.
    text: Option<(String, Vec<LineList>)>,
}

impl LayerTarget {
    fn of(doc: &AkDesignDocument, id: &NodeId) -> Option<Self> {
        let mode = |n: &NodeRecord| n.auto_layout.as_ref().map_or(LayoutMode::None, |a| a.mode);
        let node = doc.nodes.get(id)?;
        let own = mode(node);
        let component = node
            .component_id
            .as_ref()
            .filter(|_| own == LayoutMode::None && node.kind == NodeKind::Instance)
            .and_then(|c| doc.nodes.get(c))
            .filter(|c| c.kind == NodeKind::Component)
            .map_or(LayoutMode::None, mode);
        // The children of an instance sit in slots of its component, whose axis it does not tell.
        let parent = node
            .parent
            .as_ref()
            .and_then(|p| doc.nodes.get(p))
            .filter(|p| p.kind != NodeKind::Instance)
            .map_or(LayoutMode::None, mode);
        let (grows, stretches) = (
            node.layout_grow > 0.0,
            node.align_self == Some(Align::Stretch),
        );
        let (by_parent_h, by_parent_v) = match main_axis(parent) {
            Some(Axis::Horizontal) => (Some(grows), Some(stretches)),
            Some(Axis::Vertical) => (Some(stretches), Some(grows)),
            None => (None, None),
        };
        let fills = |by_parent: Option<bool>, sizing: SizingMode| {
            by_parent.is_some_and(|by_parent| by_parent || sizing == SizingMode::Fill)
        };
        Some(Self {
            known: true,
            own: if own == LayoutMode::None {
                component
            } else {
                own
            },
            parent,
            fills_h: fills(by_parent_h, node.layout_sizing_h),
            fills_v: fills(by_parent_v, node.layout_sizing_v),
            align_self: node.align_self,
            font: node.text.as_ref().map(|t| t.default_style.font.clone()),
            text: None,
        })
    }

    fn heap_bytes(&self) -> usize {
        let font = self.font.as_ref();
        let font = font.map_or(0, |f| f.family.capacity() + f.style.capacity());
        let text = self.text.as_ref();
        font + text.map_or(0, |(text, list)| {
            text.capacity() + std::mem::size_of_val(&**list)
        })
    }
}

fn target_id(target_path: &str) -> Option<NodeId> {
    let last = target_path.rsplit('/').find(|s| !s.is_empty());
    last.map(NodeId::new)
}

/// Collects the nodes that the layer overrides of `doc` land on.
pub(super) fn collect_layer_targets(
    doc: &AkDesignDocument,
    budget: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<BTreeMap<NodeId, LayerTarget>> {
    let mut out = BTreeMap::new();
    for ov in doc.nodes.values().flat_map(|n| &n.instance_overrides) {
        let states_list = match &ov.value {
            OverrideValue::Layer(layer) => {
                let text_box = layer.text_box.as_ref();
                text_box.is_some_and(|text_box| text_box.list.is_some())
            }
            OverrideValue::Text(_) => false,
            _ => continue,
        };
        let Some(id) = target_id(&ov.target_path) else {
            continue;
        };
        let text = doc.nodes.get(&id).and_then(|node| node.text.as_ref());
        let text = text.filter(|text| states_list || text.has_list());
        let text = text.map(|text| (text.content.clone(), text.list.clone()));
        if text.is_none() && matches!(ov.value, OverrideValue::Text(_)) {
            continue;
        }
        if out
            .get(&id)
            .is_none_or(|known: &LayerTarget| known.text.is_none() && text.is_some())
            && let Some(mut target) = LayerTarget::of(doc, &id)
        {
            target.text = text;
            let bytes = TARGET_ENTRY + id.0.len() + target.heap_bytes();
            reserve_additional(budget, res, bytes)?;
            out.insert(id, target);
        }
    }
    Ok(out)
}

pub(in crate::kiwi::convert) fn layer_export_error(target_path: &str, why: &str) -> DesignError {
    DesignError::UnsupportedFeature(format!(
        "layer override `{target_path}` cannot be written to .fig: {why}"
    ))
}

/// Converts a layer override into the fields of its `symbolOverrides` row.
pub(in crate::kiwi::convert) fn layer_to_row_fields(
    layer: &LayerOverride,
    target_path: &str,
    schema: &KiwiSchema,
) -> DesignResult<BTreeMap<String, K>> {
    let target = target_id(target_path)
        .and_then(|id| with_map(|m| m.layer_targets.get(&id).cloned()))
        .unwrap_or_default();
    let mut fields =
        row_fields(layer, &target).map_err(|why| layer_export_error(target_path, why))?;
    if layer.clears_guides {
        fields.insert(guides::LAYOUT.to_owned(), K::Array(Vec::new()));
    }
    if let Some(exports) = &layer.exports {
        let presets = export_presets::presets_to_kiwi(exports, target_path, schema)?;
        fields.insert(export_presets::FIELD.to_owned(), presets);
    }
    if let Some(link) = &layer.link {
        fields.insert(links::FIELD.to_owned(), links::to_wire(link.link())?);
    }
    let unknown = fields
        .keys()
        .find(|k| schema.field_of("NodeChange", k).is_none());
    if let Some(key) = unknown {
        let why = format!("the file schema has no `{key}`");
        return Err(layer_export_error(target_path, &why));
    }
    Ok(fields)
}

/// The `textData` of a row that states `text`, `list` or both for the text at `target_path`.
pub(in crate::kiwi::convert) fn text_to_row(
    text: Option<&str>,
    list: Option<&[LineList]>,
    target_path: &str,
) -> DesignResult<K> {
    let target = target_id(target_path);
    let target = target.and_then(|id| with_map(|m| m.layer_targets.get(&id)?.text.clone()));
    let (own_text, own_list) = target.unzip();
    let Some(text) = text.or(own_text.as_deref()) else {
        let why = "its list needs a text, and the target has none";
        return Err(layer_export_error(target_path, why));
    };
    let mut fields = BTreeMap::from([("characters".to_owned(), K::String(text.to_owned()))]);
    if let Some(list) = list.or(own_list.as_deref()) {
        fields.insert("lines".to_owned(), lists::list_to_wire(text, list));
    }
    Ok(K::Object(fields))
}

/// An override names its font without the font files; the families of the real files need none.
static NO_FACES: FontFaces = FontFaces::new();

fn row_fields(
    layer: &LayerOverride,
    target: &LayerTarget,
) -> Result<BTreeMap<String, K>, &'static str> {
    if layer.visual.is_some() {
        return Err("its visual fields come from a render-only import, which cannot be exported");
    }
    if layer.float_values().any(|v| !v.is_finite()) {
        return Err("a value is not finite");
    }
    let mut out = BTreeMap::new();
    if let Some(name) = &layer.name {
        out.insert("name".to_owned(), K::String(name.to_string()));
    }
    if let Some(locked) = layer.locked {
        out.insert("locked".to_owned(), K::Bool(locked));
    }
    if let Some(proportions) = layer.proportions {
        proportions::write_row(&mut out, proportions);
    }
    if let Some(arc) = layer.arc_data {
        let angles = [
            ("startingAngle", arc.start_angle),
            ("endingAngle", arc.end_angle),
            ("innerRadius", arc.inner_radius),
        ];
        let angles = angles.map(|(k, v)| (k.to_owned(), K::Float(v)));
        out.insert("arcData".to_owned(), K::Object(angles.into()));
    }
    let padding = layer.padding.clone().unwrap_or_default();
    let spacing = layer.spacing.clone().unwrap_or_default();
    let grid = target.own == LayoutMode::Grid;
    for (key, value) in [
        ("strokeWeight", layer.stroke_weight),
        ("stackVerticalPadding", padding.top),
        ("stackPaddingRight", padding.right),
        ("stackPaddingBottom", padding.bottom),
        ("stackHorizontalPadding", padding.left),
        ("stackSpacing", spacing.gap),
        ("gridColumnGap", spacing.gap.filter(|_| grid)),
        ("stackCounterSpacing", spacing.counter_axis),
        ("gridRowGap", spacing.counter_axis.filter(|_| grid)),
    ] {
        if let Some(value) = value {
            out.insert(key.to_owned(), K::Float(value));
        }
    }
    if let Some(sizing) = &layer.sizing {
        write_sizing(sizing, target, &mut out)?;
    }
    if let Some(font) = &layer.font {
        if let Some(name) = full_font_name(font, target.font.as_ref())? {
            out.insert("fontName".to_owned(), font_name_to_kiwi(&name, &NO_FACES));
        }
        if let Some(size) = font.size {
            out.insert("fontSize".to_owned(), K::Float(size));
        }
        if let Some(height) = font.line_height {
            out.insert("lineHeight".to_owned(), line_height_to_kiwi(height));
        }
        if let Some(spacing) = font.letter_spacing {
            out.insert("letterSpacing".to_owned(), letter_spacing_to_kiwi(spacing));
        }
    }
    if let Some(text_box) = &layer.text_box {
        out.extend(text_box::to_wire(text_box));
    }
    Ok(out)
}

fn write_sizing(
    sizing: &LayerSizingOverride,
    target: &LayerTarget,
    out: &mut BTreeMap<String, K>,
) -> Result<(), &'static str> {
    let (own_main, parent_main) = (main_axis(target.own), main_axis(target.parent));
    for (axis, value, fills) in [
        (Axis::Horizontal, sizing.horizontal, target.fills_h),
        (Axis::Vertical, sizing.vertical, target.fills_v),
    ] {
        let Some(value) = value else { continue };
        if let Some(own_main) = own_main {
            let key = if own_main == axis {
                "stackPrimarySizing"
            } else {
                "stackCounterSizing"
            };
            out.insert(key.to_owned(), K::enum_named(sizing_to_wire(value)));
        }
        let fill = match (value, own_main) {
            (SizingMode::Fill, _) => true,
            (SizingMode::Hug, None) => {
                return Err("hug sizing needs a target with a row or column layout");
            }
            (SizingMode::Hug, Some(_)) if !fills => continue,
            // Only a row or column parent can make a target fill, so there is nothing to undo.
            (SizingMode::Fixed, _) if target.known && parent_main.is_none() => continue,
            (SizingMode::Fixed | SizingMode::Hug, _) => false,
        };
        let Some(parent_main) = parent_main else {
            return Err("the target has no parent with a known row or column layout");
        };
        if parent_main == axis {
            let grow = K::Float(f32::from(u8::from(fill)));
            out.insert("stackChildPrimaryGrow".to_owned(), grow);
        } else {
            let align = match target.align_self {
                _ if fill => "STRETCH",
                Some(align) if align != Align::Stretch => align_to_child_align_self_wire(align),
                _ => "AUTO",
            };
            out.insert("stackChildAlignSelf".to_owned(), K::enum_named(align));
        }
    }
    Ok(())
}

/// `FontName` is a wire struct with no optional parts, so unstated ones come from the target's font.
fn full_font_name(
    font: &LayerFontOverride,
    target: Option<&FontSpec>,
) -> Result<Option<FontSpec>, &'static str> {
    if font.family.is_none()
        && font.style.is_none()
        && font.weight.is_none()
        && font.italic.is_none()
    {
        return Ok(None);
    }
    let base = || target.ok_or("the target has no font to complete a partial font name with");
    let family = match &font.family {
        Some(family) => family.clone(),
        None => base()?.family.clone(),
    };
    let (style, weight, italic) = match &font.style {
        Some(style) => {
            let (weight, italic) = infer_font_weight_and_italic(style);
            (style.clone(), weight, italic)
        }
        None => {
            let base = base()?;
            // An empty style makes the exporter name the style after weight and italic.
            let restyled = font.weight.is_some() || font.italic.is_some();
            let style = if restyled {
                String::new()
            } else {
                base.style.clone()
            };
            (style, base.weight, base.italic)
        }
    };
    let name = FontSpec {
        family,
        style,
        weight: font.weight.unwrap_or(weight),
        italic: font.italic.unwrap_or(italic),
    };
    let (weight, italic) = infer_font_weight_and_italic(&font_style_name(&name, &NO_FACES).name);
    if font.weight.is_some_and(|w| w != weight) || font.italic.is_some_and(|i| i != italic) {
        return Err("the wire has only a style name, which does not give this weight and italic");
    }
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::SizingMode::{Fill, Fixed, Hug};
    use crate::ir::{AutoLayout, InstanceOverride, LetterSpacing, TextData};
    use crate::kiwi::schema_table::{
        decode_message_exact, encode_message_strict, try_default_fig_schema,
    };

    fn obj<const N: usize>(entries: [(&str, K); N]) -> K {
        K::Object(entries.map(|(k, v)| (k.to_owned(), v)).into())
    }

    fn en(name: &str) -> K {
        K::enum_named(name)
    }

    fn target(own: LayoutMode, parent: LayoutMode) -> LayerTarget {
        LayerTarget {
            known: true,
            own,
            parent,
            ..LayerTarget::default()
        }
    }

    fn mode_to_wire(mode: LayoutMode) -> &'static str {
        match mode {
            LayoutMode::Horizontal => "HORIZONTAL",
            LayoutMode::Vertical => "VERTICAL",
            LayoutMode::Grid => "GRID",
            LayoutMode::None => "NONE",
        }
    }

    fn sized(horizontal: Option<SizingMode>, vertical: Option<SizingMode>) -> LayerOverride {
        LayerOverride {
            sizing: Some(LayerSizingOverride {
                horizontal,
                vertical,
            }),
            ..LayerOverride::default()
        }
    }

    fn with_font(font: LayerFontOverride) -> LayerOverride {
        LayerOverride {
            font: Some(font),
            ..LayerOverride::default()
        }
    }

    /// Sends `row` through the binary codec, so field names and enum labels are checked too.
    fn through_wire(row: BTreeMap<String, K>) -> K {
        let schema = try_default_fig_schema().unwrap();
        let bytes = encode_message_strict(schema, "NodeChange", &K::Object(row)).unwrap();
        decode_message_exact(schema, "NodeChange", &bytes).unwrap()
    }

    fn assert_round_trip(row: &K, target: &LayerTarget) -> LayerOverride {
        let wire = |mode| (mode != LayoutMode::None).then(|| mode_to_wire(mode));
        let own = wire(target.own);
        let layer = layer_from_row(row, own, wire(target.parent)).unwrap();
        let written = through_wire(row_fields(&layer, target).unwrap());
        assert_eq!(
            layer_from_row(&written, own, wire(target.parent)),
            Some(layer.clone())
        );
        layer
    }

    #[test]
    fn row_without_layer_fields_gives_no_override() {
        let row = obj([
            ("opacity", K::Float(0.5)),
            ("stackMode", en("VERTICAL")),
            ("stackCounterSpacing", K::Float(f32::NAN)),
            ("strokeWeight", K::Float(f32::INFINITY)),
        ]);
        assert_eq!(layer_from_row(&row, None, None), None);
    }

    #[test]
    fn a_name_and_a_lock_round_trip() {
        let row = obj([
            ("name", K::String("Now".into())),
            ("locked", K::Bool(false)),
        ]);
        let layer = assert_round_trip(&row, &LayerTarget::default());
        assert_eq!(
            (layer.name.as_deref(), layer.locked),
            (Some("Now"), Some(false))
        );
    }

    #[test]
    fn a_text_box_round_trips_field_by_field() {
        let cases = [
            ("textAutoResize", en("NONE"), en("HEIGHT")),
            ("textTruncation", en("ENDING"), en("DISABLED")),
            ("maxLines", K::Int(2), K::Int(0)),
            ("textAlignHorizontal", en("LEFT"), en("JUSTIFIED")),
            ("textAlignVertical", en("TOP"), en("BOTTOM")),
        ];
        let plain = target(LayoutMode::None, LayoutMode::Horizontal);
        for (key, one, other) in cases {
            let [one, other] = [one, other].map(|value| {
                let row = through_wire([(key.to_owned(), value)].into());
                let layer = assert_round_trip(&row, &plain);
                let written = row_fields(&layer, &plain).unwrap();
                assert_eq!(written.keys().collect::<Vec<_>>(), [key]);
                layer
            });
            assert_ne!(one, other, "{key}");
        }
    }

    #[test]
    fn stated_fields_round_trip_alone() {
        let plain = target(LayoutMode::Horizontal, LayoutMode::None);
        let row = obj([("strokeWeight", K::Float(2.5))]);
        let layer = assert_round_trip(&row, &plain);
        assert_eq!(
            layer,
            LayerOverride {
                stroke_weight: Some(2.5),
                ..LayerOverride::default()
            }
        );
        let written = row_fields(&layer, &plain).unwrap();
        assert_eq!(written.keys().collect::<Vec<_>>(), ["strokeWeight"]);

        let arc = obj([
            ("endingAngle", K::Float(1.5)),
            ("innerRadius", K::Float(0.4)),
        ]);
        let layer = assert_round_trip(&obj([("arcData", arc)]), &plain);
        let arc = layer.arc_data.unwrap();
        assert_eq!(
            (arc.start_angle, arc.end_angle, arc.inner_radius),
            (0.0, 1.5, 0.4)
        );
    }

    #[test]
    fn stack_padding_is_the_base_of_unstated_sides() {
        let plain = target(LayoutMode::Horizontal, LayoutMode::None);
        let row = obj([
            ("stackPadding", K::Float(8.0)),
            ("stackVerticalPadding", K::Float(2.0)),
        ]);
        let padding = assert_round_trip(&row, &plain).padding.unwrap();
        assert_eq!((padding.top, padding.left), (Some(2.0), Some(8.0)));
        assert_eq!((padding.right, padding.bottom), (Some(8.0), Some(8.0)));

        let row = obj([("stackHorizontalPadding", K::Float(3.0))]);
        let padding = assert_round_trip(&row, &plain).padding.unwrap();
        let only_left = LayerPaddingOverride {
            left: Some(3.0),
            ..LayerPaddingOverride::default()
        };
        assert_eq!(padding, only_left);
    }

    #[test]
    fn spacing_reads_grid_gaps_only_in_a_grid() {
        let row = obj([
            ("gridColumnGap", K::Float(4.0)),
            ("gridRowGap", K::Float(6.0)),
            ("stackCounterSpacing", K::Float(f32::NAN)),
        ]);
        let grid = target(LayoutMode::Grid, LayoutMode::None);
        let spacing = assert_round_trip(&row, &grid).spacing.unwrap();
        assert_eq!((spacing.gap, spacing.counter_axis), (Some(4.0), Some(6.0)));
        assert_eq!(layer_from_row(&row, Some("HORIZONTAL"), None), None);
    }

    #[test]
    fn own_sizing_follows_the_target_axis() {
        let row = obj([("stackPrimarySizing", en("RESIZE_TO_FIT_WITH_IMPLICIT_SIZE"))]);
        let row_target = target(LayoutMode::Horizontal, LayoutMode::None);
        let column_target = target(LayoutMode::Vertical, LayoutMode::None);
        assert_eq!(assert_round_trip(&row, &row_target), sized(Some(Hug), None));
        assert_eq!(
            assert_round_trip(&row, &column_target),
            sized(None, Some(Hug))
        );
        assert_eq!(layer_from_row(&row, None, Some("VERTICAL")), None);

        let turned = obj([
            ("stackMode", en("VERTICAL")),
            ("stackPrimarySizing", en("FIXED")),
        ]);
        assert_eq!(
            assert_round_trip(&turned, &row_target),
            sized(None, Some(Fixed))
        );
    }

    #[test]
    fn child_fill_follows_the_parent_axis() {
        let grow = obj([("stackChildPrimaryGrow", K::Float(1.0))]);
        let stretch = obj([("stackChildAlignSelf", en("STRETCH"))]);
        for own in [
            LayoutMode::None,
            LayoutMode::Horizontal,
            LayoutMode::Vertical,
        ] {
            let in_row = target(own, LayoutMode::Horizontal);
            let in_column = target(own, LayoutMode::Vertical);
            assert_eq!(assert_round_trip(&grow, &in_row), sized(Some(Fill), None));
            assert_eq!(
                assert_round_trip(&grow, &in_column),
                sized(None, Some(Fill))
            );
            assert_eq!(
                assert_round_trip(&stretch, &in_row),
                sized(None, Some(Fill))
            );
            assert_eq!(
                assert_round_trip(&stretch, &in_column),
                sized(Some(Fill), None)
            );
        }
        assert_eq!(layer_from_row(&grow, Some("HORIZONTAL"), None), None);
        assert_eq!(
            layer_from_row(&grow, Some("HORIZONTAL"), Some("GRID")),
            None
        );
    }

    #[test]
    fn leaving_fill_resets_the_child_fields() {
        let filling = LayerTarget {
            fills_h: true,
            fills_v: true,
            ..target(LayoutMode::Vertical, LayoutMode::Horizontal)
        };
        let fields = row_fields(&sized(Some(Hug), Some(Fixed)), &filling).unwrap();
        assert_eq!(fields["stackChildPrimaryGrow"], K::Float(0.0));
        assert_eq!(fields["stackChildAlignSelf"], en("AUTO"));

        let leaf = target(LayoutMode::None, LayoutMode::Horizontal);
        let row = obj([
            ("stackChildPrimaryGrow", K::Float(0.0)),
            ("stackChildAlignSelf", en("AUTO")),
        ]);
        assert_eq!(
            assert_round_trip(&row, &leaf),
            sized(Some(Fixed), Some(Fixed))
        );
        let centered = LayerTarget {
            align_self: Some(Align::Center),
            ..leaf
        };
        let fields = row_fields(&sized(None, Some(Fixed)), &centered).unwrap();
        assert_eq!(fields["stackChildAlignSelf"], en("CENTER"));
    }

    #[test]
    fn target_without_a_wire_mode_keeps_only_parent_sizing() {
        let turned_on = obj([
            ("stackMode", en("VERTICAL")),
            ("stackPrimarySizing", en("RESIZE_TO_FIT_WITH_IMPLICIT_SIZE")),
        ]);
        assert_eq!(layer_from_row(&turned_on, None, Some("HORIZONTAL")), None);

        // A nested instance may leave its mode to the component, which only the export sees.
        let nested = target(LayoutMode::Vertical, LayoutMode::Horizontal);
        for (grow, size) in [(0.0, Fixed), (1.0, Fill)] {
            let row = obj([("stackChildPrimaryGrow", K::Float(grow))]);
            let layer = layer_from_row(&row, None, Some("HORIZONTAL")).unwrap();
            assert_eq!(layer, sized(Some(size), None));
            let written = through_wire(row_fields(&layer, &nested).unwrap());
            assert_eq!(label(&written, "stackCounterSizing"), Some("FIXED"));
            assert_eq!(
                layer_from_row(&written, None, Some("HORIZONTAL")),
                Some(layer)
            );
        }
    }

    #[test]
    fn sizing_without_a_known_axis_is_an_error() {
        let free = target(LayoutMode::None, LayoutMode::None);
        assert!(row_fields(&sized(Some(Hug), None), &free).is_err());
        assert!(row_fields(&sized(Some(Fill), None), &free).is_err());
        assert!(
            row_fields(&sized(Some(Fixed), None), &free)
                .unwrap()
                .is_empty()
        );
        assert!(row_fields(&sized(Some(Fixed), None), &LayerTarget::default()).is_err());
        let nan = LayerOverride {
            stroke_weight: Some(f32::NAN),
            ..LayerOverride::default()
        };
        assert!(row_fields(&nan, &free).is_err());
    }

    #[test]
    fn visual_fields_refuse_export() {
        let layer = LayerOverride {
            stroke_weight: Some(2.0),
            visual: Some(Box::default()),
            ..LayerOverride::default()
        };
        let schema = try_default_fig_schema().unwrap();
        let error = layer_to_row_fields(&layer, "card/label", schema).unwrap_err();
        assert!(error.to_string().contains("render-only"), "{error}");
    }

    #[test]
    fn font_fields_round_trip_without_inventing_a_font_name() {
        let text = LayerTarget::default();
        let layer = assert_round_trip(&obj([("fontSize", K::Float(18.0))]), &text);
        let written = row_fields(&layer, &text).unwrap();
        assert_eq!(written.keys().collect::<Vec<_>>(), ["fontSize"]);

        let name = obj([
            ("family", K::String("Roboto".into())),
            ("style", K::String("SemiBold Italic".into())),
            ("postscript", K::String(String::new())),
        ]);
        let spacing = obj([("value", K::Float(2.0)), ("units", en("PERCENT"))]);
        let row = obj([("fontName", name), ("letterSpacing", spacing)]);
        let font = assert_round_trip(&row, &text).font.unwrap();
        assert_eq!(font.family.as_deref(), Some("Roboto"));
        assert_eq!((font.weight, font.italic), (Some(600), Some(true)));
        assert_eq!(font.letter_spacing, Some(LetterSpacing::Percent(2.0)));
        assert_eq!((font.size, font.line_height), (None, None));

        for units in ["RAW", "PERCENT", "PIXELS"] {
            for value in [1.0, 1.1, 1.333, 87.3, 100.0, 133.3, 149.99] {
                let height = obj([("value", K::Float(value)), ("units", en(units))]);
                assert_round_trip(&obj([("lineHeight", height)]), &text);
            }
        }
    }

    #[test]
    fn partial_font_name_is_completed_from_the_target() {
        let text = LayerTarget {
            font: Some(FontSpec {
                family: "Inter".into(),
                style: "Bold".into(),
                weight: 700,
                italic: false,
            }),
            ..LayerTarget::default()
        };
        let written = |font: LayerFontOverride, target: &LayerTarget| {
            let fields = row_fields(&with_font(font), target)?;
            let name = &fields["fontName"];
            let part = |key| label(name, key).unwrap_or("").to_owned();
            Ok::<_, &'static str>((part("family"), part("style")))
        };
        let family = LayerFontOverride {
            family: Some("Roboto".into()),
            ..LayerFontOverride::default()
        };
        let style = LayerFontOverride {
            style: Some("Regular".into()),
            ..LayerFontOverride::default()
        };
        let italic = LayerFontOverride {
            italic: Some(true),
            ..LayerFontOverride::default()
        };
        let clash = LayerFontOverride {
            weight: Some(300),
            style: Some("Bold".into()),
            ..LayerFontOverride::default()
        };
        let pair = |family: &str, style: &str| Ok((family.to_owned(), style.to_owned()));
        assert_eq!(written(family.clone(), &text), pair("Roboto", "Bold"));
        assert_eq!(written(style, &text), pair("Inter", "Regular"));
        assert_eq!(written(italic, &text), pair("Inter", "Bold Italic"));
        assert!(written(clash, &text).is_err());
        assert!(written(family, &LayerTarget::default()).is_err());
    }

    #[test]
    fn targets_are_collected_with_their_modes_and_font() {
        let mut doc = AkDesignDocument::default();
        let layout = |mode| {
            Some(AutoLayout {
                mode,
                ..AutoLayout::default()
            })
        };
        let mut add = |id: &str, parent: Option<&str>, kind: NodeKind, mode: LayoutMode| {
            let node = NodeRecord {
                id: id.into(),
                parent: parent.map(NodeId::new),
                kind,
                auto_layout: layout(mode),
                ..NodeRecord::default()
            };
            doc.nodes.insert(id.into(), node);
        };
        add("card", None, NodeKind::Component, LayoutMode::Horizontal);
        add("chip", None, NodeKind::Component, LayoutMode::Vertical);
        add("label", Some("card"), NodeKind::Text, LayoutMode::None);
        add("nested", Some("card"), NodeKind::Instance, LayoutMode::None);
        add("inst", None, NodeKind::Instance, LayoutMode::None);
        let mut node = |id: &str| doc.nodes.remove(&NodeId::new(id)).unwrap();
        let (mut label, mut nested, mut inst) = (node("label"), node("nested"), node("inst"));
        label.text = Some(TextData::default());
        label.layout_sizing_h = Fill;
        nested.component_id = Some("chip".into());
        inst.component_id = Some("card".into());
        inst.instance_overrides = ["label", "nested", "gone"]
            .map(|id| InstanceOverride {
                target_path: format!("card/{id}"),
                value: OverrideValue::Layer(Box::default()),
            })
            .into();
        for n in [label, nested, inst] {
            doc.nodes.insert(n.id.clone(), n);
        }

        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).unwrap();
        let targets = collect_layer_targets(&doc, &budget, &mut res).unwrap();
        assert_eq!(targets.len(), 2);
        assert!(res.bytes() > 0);
        let label = &targets[&NodeId::new("label")];
        assert_eq!(
            (label.own, label.parent),
            (LayoutMode::None, LayoutMode::Horizontal)
        );
        assert!(label.fills_h && !label.fills_v && label.font.is_some());
        let nested = &targets[&NodeId::new("nested")];
        assert_eq!(nested.own, LayoutMode::Vertical);
    }
}
