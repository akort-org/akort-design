//! Single source of truth for the keys stored in `VariableBindings.fields`.

use std::collections::BTreeMap;

use super::VariableType;

/// One concrete node property that a variable can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BindingField {
    Width,
    Height,
    MinWidth,
    MaxWidth,
    MinHeight,
    MaxHeight,
    Gap,
    CounterAxisSpacing,
    GridRowGap,
    GridColumnGap,
    PaddingTop,
    PaddingRight,
    PaddingBottom,
    PaddingLeft,
    CornerRadiusTopLeft,
    CornerRadiusTopRight,
    CornerRadiusBottomRight,
    CornerRadiusBottomLeft,
    Opacity,
    Visible,
    StrokeWeight,
    BorderTopWeight,
    BorderRightWeight,
    BorderBottomWeight,
    BorderLeftWeight,
    FontSize,
    LineHeight,
    LetterSpacing,
    ParagraphSpacing,
    ParagraphIndent,
    FontFamily,
    FontStyle,
    TextContent,
    TextColor,
    TextRunColor(usize),
    Fill(usize),
    Stroke(usize),
    FillStop { paint: usize, stop: usize },
    StrokeStop { paint: usize, stop: usize },
}

impl BindingField {
    /// The only type of variable that has an effect on the field.
    pub fn value_type(self) -> VariableType {
        match self {
            Self::Visible => VariableType::Boolean,
            Self::FontFamily | Self::FontStyle | Self::TextContent => VariableType::String,
            Self::TextColor
            | Self::TextRunColor(_)
            | Self::Fill(_)
            | Self::Stroke(_)
            | Self::FillStop { .. }
            | Self::StrokeStop { .. } => VariableType::Color,
            Self::Width
            | Self::Height
            | Self::MinWidth
            | Self::MaxWidth
            | Self::MinHeight
            | Self::MaxHeight
            | Self::Gap
            | Self::CounterAxisSpacing
            | Self::GridRowGap
            | Self::GridColumnGap
            | Self::PaddingTop
            | Self::PaddingRight
            | Self::PaddingBottom
            | Self::PaddingLeft
            | Self::CornerRadiusTopLeft
            | Self::CornerRadiusTopRight
            | Self::CornerRadiusBottomRight
            | Self::CornerRadiusBottomLeft
            | Self::Opacity
            | Self::StrokeWeight
            | Self::BorderTopWeight
            | Self::BorderRightWeight
            | Self::BorderBottomWeight
            | Self::BorderLeftWeight
            | Self::FontSize
            | Self::LineHeight
            | Self::LetterSpacing
            | Self::ParagraphSpacing
            | Self::ParagraphIndent => VariableType::Float,
        }
    }
}

/// One name of each field and shorthand, to suggest in place of an unknown one.
pub(crate) const BINDING_FIELD_NAMES: &[&str] = &[
    "width",
    "height",
    "size",
    "min_width",
    "max_width",
    "min_height",
    "max_height",
    "gap",
    "counter_axis_spacing",
    "grid_row_gap",
    "grid_column_gap",
    "padding",
    "padding.x",
    "padding.y",
    "padding.top",
    "padding.right",
    "padding.bottom",
    "padding.left",
    "corner_radius",
    "corner_radius.top_left",
    "corner_radius.top_right",
    "corner_radius.bottom_right",
    "corner_radius.bottom_left",
    "opacity",
    OPACITY_PERCENT_KEY,
    "visible",
    "stroke_weight",
    "border_top_weight",
    "border_right_weight",
    "border_bottom_weight",
    "border_left_weight",
    "font_size",
    "line_height",
    "letter_spacing",
    "paragraph_spacing",
    "paragraph_indent",
    "font_family",
    "font_style",
    "text.content",
    "text.color",
    "text.runs[0].color",
    "fill",
    "fills[0].color",
    "fills[0].stops[0].color",
    "stroke",
    "strokes[0].color",
    "strokes[0].stops[0].color",
];
/// Key of an opacity binding whose variable holds percent, as in Figma; under any other opacity key it holds the fraction.
pub const OPACITY_PERCENT_KEY: &str = "opacity_percent";

/// What a raw key addresses, from most specific (`Field`) to least specific (`AllShorthand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingKeyTarget {
    Field(BindingField),
    AxisShorthand(&'static [BindingField]),
    AllShorthand(&'static [BindingField]),
}

const PADDING_X: &[BindingField] = &[BindingField::PaddingLeft, BindingField::PaddingRight];
const PADDING_Y: &[BindingField] = &[BindingField::PaddingTop, BindingField::PaddingBottom];
const PADDING_ALL: &[BindingField] = &[
    BindingField::PaddingTop,
    BindingField::PaddingRight,
    BindingField::PaddingBottom,
    BindingField::PaddingLeft,
];
const CORNERS_ALL: &[BindingField] = &[
    BindingField::CornerRadiusTopLeft,
    BindingField::CornerRadiusTopRight,
    BindingField::CornerRadiusBottomRight,
    BindingField::CornerRadiusBottomLeft,
];
const SIZE_ALL: &[BindingField] = &[BindingField::Width, BindingField::Height];

impl BindingKeyTarget {
    /// Whether this target drives `field`; a gradient stop never covers its parent paint.
    pub fn covers(&self, field: BindingField) -> bool {
        match self {
            Self::Field(own) => *own == field,
            Self::AxisShorthand(fields) | Self::AllShorthand(fields) => fields.contains(&field),
        }
    }

    /// Every shorthand stands for numbers.
    pub fn value_type(&self) -> VariableType {
        match self {
            Self::Field(own) => own.value_type(),
            Self::AxisShorthand(_) | Self::AllShorthand(_) => VariableType::Float,
        }
    }

    fn specificity(&self) -> u8 {
        match self {
            Self::AllShorthand(_) => 0,
            Self::AxisShorthand(_) => 1,
            Self::Field(_) => 2,
        }
    }
}

/// Parses a stored key (exact, case-sensitive); `None` means the key is not a known binding.
pub fn binding_key(raw: &str) -> Option<BindingKeyTarget> {
    shorthand_key(raw).or_else(|| {
        named_field(raw)
            .or_else(|| indexed_field(raw))
            .map(BindingKeyTarget::Field)
    })
}

/// Token bound to `field`: Field > AxisShorthand > AllShorthand, and on a tie the last key in map order wins (as layout applies them).
pub fn effective_binding(fields: &BTreeMap<String, String>, field: BindingField) -> Option<&str> {
    let mut best: Option<(u8, &str)> = None;
    for (key, token) in fields {
        let Some(target) = binding_key(key).filter(|target| target.covers(field)) else {
            continue;
        };
        let rank = target.specificity();
        if best.is_none_or(|(best_rank, _)| rank >= best_rank) {
            best = Some((rank, token.as_str()));
        }
    }
    best.map(|(_, token)| token)
}

/// Whether the stored key `raw` drives `field`, directly or through a shorthand.
pub fn binding_covers_field(raw: &str, field: BindingField) -> bool {
    binding_key(raw).is_some_and(|target| target.covers(field))
}

/// Fields a shorthand key expands to; EMPTY for every non-shorthand key, known or unknown.
pub fn expand_shorthand_fields(raw: &str) -> &'static [BindingField] {
    match shorthand_key(raw) {
        Some(BindingKeyTarget::AxisShorthand(fields) | BindingKeyTarget::AllShorthand(fields)) => {
            fields
        }
        Some(BindingKeyTarget::Field(_)) | None => &[],
    }
}

fn shorthand_key(raw: &str) -> Option<BindingKeyTarget> {
    Some(match raw {
        "padding_x" | "paddingX" | "padding.x" => BindingKeyTarget::AxisShorthand(PADDING_X),
        "padding_y" | "paddingY" | "padding.y" => BindingKeyTarget::AxisShorthand(PADDING_Y),
        "padding" | "auto_layout.padding" => BindingKeyTarget::AllShorthand(PADDING_ALL),
        "corner_radii" | "corner_radius" | "cornerRadius" | "CORNER_RADIUS" | "radius"
        | "rounded" => BindingKeyTarget::AllShorthand(CORNERS_ALL),
        "size" => BindingKeyTarget::AllShorthand(SIZE_ALL),
        _ => return None,
    })
}

fn named_field(raw: &str) -> Option<BindingField> {
    Some(match raw {
        "width" | "WIDTH" => BindingField::Width,
        "height" | "HEIGHT" => BindingField::Height,
        "min_width" | "minWidth" | "MIN_WIDTH" => BindingField::MinWidth,
        "max_width" | "maxWidth" | "MAX_WIDTH" => BindingField::MaxWidth,
        "min_height" | "minHeight" | "MIN_HEIGHT" => BindingField::MinHeight,
        "max_height" | "maxHeight" | "MAX_HEIGHT" => BindingField::MaxHeight,
        "gap" | "spacing" | "item_spacing" | "itemSpacing" | "auto_layout.gap"
        | "STACK_SPACING" => BindingField::Gap,
        "counter_axis_spacing"
        | "counterAxisSpacing"
        | "auto_layout.counter_axis_spacing"
        | "STACK_COUNTER_SPACING" => BindingField::CounterAxisSpacing,
        "grid_row_gap" | "gridRowGap" | "GRID_ROW_GAP" => BindingField::GridRowGap,
        "grid_column_gap" | "gridColumnGap" | "GRID_COLUMN_GAP" => BindingField::GridColumnGap,
        "padding.top"
        | "padding_top"
        | "paddingTop"
        | "auto_layout.padding.top"
        | "STACK_PADDING_TOP" => BindingField::PaddingTop,
        "padding.right"
        | "padding_right"
        | "paddingRight"
        | "auto_layout.padding.right"
        | "STACK_PADDING_RIGHT" => BindingField::PaddingRight,
        "padding.bottom"
        | "padding_bottom"
        | "paddingBottom"
        | "auto_layout.padding.bottom"
        | "STACK_PADDING_BOTTOM" => BindingField::PaddingBottom,
        "padding.left"
        | "padding_left"
        | "paddingLeft"
        | "auto_layout.padding.left"
        | "STACK_PADDING_LEFT" => BindingField::PaddingLeft,
        "corner_radius.top_left"
        | "corner_radii.top_left"
        | "top_left_radius"
        | "topLeftRadius"
        | "RECTANGLE_TOP_LEFT_CORNER_RADIUS" => BindingField::CornerRadiusTopLeft,
        "corner_radius.top_right"
        | "corner_radii.top_right"
        | "top_right_radius"
        | "topRightRadius"
        | "RECTANGLE_TOP_RIGHT_CORNER_RADIUS" => BindingField::CornerRadiusTopRight,
        "corner_radius.bottom_right"
        | "corner_radii.bottom_right"
        | "bottom_right_radius"
        | "bottomRightRadius"
        | "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS" => BindingField::CornerRadiusBottomRight,
        "corner_radius.bottom_left"
        | "corner_radii.bottom_left"
        | "bottom_left_radius"
        | "bottomLeftRadius"
        | "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS" => BindingField::CornerRadiusBottomLeft,
        "opacity" | "OPACITY" | OPACITY_PERCENT_KEY => BindingField::Opacity,
        "visible" | "VISIBLE" => BindingField::Visible,
        "stroke_weight" | "strokeWeight" | "STROKE_WEIGHT" => BindingField::StrokeWeight,
        "border_top_weight" | "borderTopWeight" | "BORDER_TOP_WEIGHT" => {
            BindingField::BorderTopWeight
        }
        "border_right_weight" | "borderRightWeight" | "BORDER_RIGHT_WEIGHT" => {
            BindingField::BorderRightWeight
        }
        "border_bottom_weight" | "borderBottomWeight" | "BORDER_BOTTOM_WEIGHT" => {
            BindingField::BorderBottomWeight
        }
        "border_left_weight" | "borderLeftWeight" | "BORDER_LEFT_WEIGHT" => {
            BindingField::BorderLeftWeight
        }
        "font_size"
        | "fontSize"
        | "FONT_SIZE"
        | "text.font_size"
        | "text.default_style.font_size"
        | "text_size"
        | "textSize" => BindingField::FontSize,
        "line_height" | "lineHeight" | "LINE_HEIGHT" => BindingField::LineHeight,
        "letter_spacing" | "letterSpacing" | "LETTER_SPACING" => BindingField::LetterSpacing,
        "paragraph_spacing" | "paragraphSpacing" | "PARAGRAPH_SPACING" => {
            BindingField::ParagraphSpacing
        }
        "paragraph_indent" | "paragraphIndent" | "PARAGRAPH_INDENT" => {
            BindingField::ParagraphIndent
        }
        "font_family" | "fontFamily" | "FONT_FAMILY" => BindingField::FontFamily,
        "font_style" | "fontStyle" | "FONT_STYLE" => BindingField::FontStyle,
        "text" | "text.content" | "characters" | "TEXT_DATA" => BindingField::TextContent,
        "text.color" | "text.default_style.color" | "text_color" | "textColor" | "color" => {
            BindingField::TextColor
        }
        "fill" | "fills" | "fill.color" | "background" | "bg" => BindingField::Fill(0),
        "stroke" | "strokes" | "stroke.color" | "border_color" | "borderColor" => {
            BindingField::Stroke(0)
        }
        _ => return None,
    })
}

fn indexed_field(raw: &str) -> Option<BindingField> {
    if let Some(rest) = raw.strip_prefix("fills") {
        let (paint, tail) = split_index(rest, &['.', '/'])?;
        return match tail {
            "" | ".color" => Some(BindingField::Fill(paint)),
            _ => stop_index(tail).map(|stop| BindingField::FillStop { paint, stop }),
        };
    }
    if let Some(rest) = raw.strip_prefix("strokes") {
        let (paint, tail) = split_index(rest, &['.', '/'])?;
        return match tail {
            "" | ".color" | ".paint.color" => Some(BindingField::Stroke(paint)),
            _ => stop_index(tail.strip_prefix(".paint").unwrap_or(tail))
                .map(|stop| BindingField::StrokeStop { paint, stop }),
        };
    }
    let (run, tail) = split_index(raw.strip_prefix("text.runs")?, &['.'])?;
    matches!(tail, ".color" | ".style.color").then_some(BindingField::TextRunColor(run))
}

fn stop_index(tail: &str) -> Option<usize> {
    let (stop, rest) = split_index(tail.strip_prefix(".stops")?, &['.'])?;
    (rest == ".color").then_some(stop)
}

/// Splits a leading `[i]` or `<separator>i` index from the rest of the key.
fn split_index<'a>(rest: &'a str, separators: &[char]) -> Option<(usize, &'a str)> {
    let (digits, tail) = if let Some(inner) = rest.strip_prefix('[') {
        inner.split_once(']')?
    } else {
        let inner = rest.strip_prefix(separators)?;
        let end = inner
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(inner.len());
        inner.split_at(end)
    };
    // `usize::from_str` accepts a leading `+`, so digits are checked first.
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().map(|index| (index, tail))
}

#[cfg(test)]
mod tests {
    use super::BindingField as F;
    use super::*;

    const FIELD_ALIASES: &[(BindingField, &str)] = &[
        (F::Width, "width WIDTH"),
        (F::Height, "height HEIGHT"),
        (F::MinWidth, "min_width minWidth MIN_WIDTH"),
        (F::MaxWidth, "max_width maxWidth MAX_WIDTH"),
        (F::MinHeight, "min_height minHeight MIN_HEIGHT"),
        (F::MaxHeight, "max_height maxHeight MAX_HEIGHT"),
        (
            F::Gap,
            "gap spacing item_spacing itemSpacing auto_layout.gap STACK_SPACING",
        ),
        (
            F::CounterAxisSpacing,
            "counter_axis_spacing counterAxisSpacing auto_layout.counter_axis_spacing \
             STACK_COUNTER_SPACING",
        ),
        (F::GridRowGap, "grid_row_gap gridRowGap GRID_ROW_GAP"),
        (
            F::GridColumnGap,
            "grid_column_gap gridColumnGap GRID_COLUMN_GAP",
        ),
        (
            F::PaddingTop,
            "padding.top padding_top paddingTop auto_layout.padding.top STACK_PADDING_TOP",
        ),
        (
            F::PaddingRight,
            "padding.right padding_right paddingRight auto_layout.padding.right \
             STACK_PADDING_RIGHT",
        ),
        (
            F::PaddingBottom,
            "padding.bottom padding_bottom paddingBottom auto_layout.padding.bottom \
             STACK_PADDING_BOTTOM",
        ),
        (
            F::PaddingLeft,
            "padding.left padding_left paddingLeft auto_layout.padding.left \
             STACK_PADDING_LEFT",
        ),
        (
            F::CornerRadiusTopLeft,
            "corner_radius.top_left corner_radii.top_left top_left_radius topLeftRadius \
             RECTANGLE_TOP_LEFT_CORNER_RADIUS",
        ),
        (
            F::CornerRadiusTopRight,
            "corner_radius.top_right corner_radii.top_right top_right_radius \
             topRightRadius RECTANGLE_TOP_RIGHT_CORNER_RADIUS",
        ),
        (
            F::CornerRadiusBottomRight,
            "corner_radius.bottom_right corner_radii.bottom_right bottom_right_radius \
             bottomRightRadius RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS",
        ),
        (
            F::CornerRadiusBottomLeft,
            "corner_radius.bottom_left corner_radii.bottom_left bottom_left_radius \
             bottomLeftRadius RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS",
        ),
        (F::Opacity, "opacity OPACITY opacity_percent"),
        (F::Visible, "visible VISIBLE"),
        (F::StrokeWeight, "stroke_weight strokeWeight STROKE_WEIGHT"),
        (
            F::BorderTopWeight,
            "border_top_weight borderTopWeight BORDER_TOP_WEIGHT",
        ),
        (
            F::BorderRightWeight,
            "border_right_weight borderRightWeight BORDER_RIGHT_WEIGHT",
        ),
        (
            F::BorderBottomWeight,
            "border_bottom_weight borderBottomWeight BORDER_BOTTOM_WEIGHT",
        ),
        (
            F::BorderLeftWeight,
            "border_left_weight borderLeftWeight BORDER_LEFT_WEIGHT",
        ),
        (
            F::FontSize,
            "font_size fontSize FONT_SIZE text.font_size text.default_style.font_size \
             text_size textSize",
        ),
        (F::LineHeight, "line_height lineHeight LINE_HEIGHT"),
        (
            F::LetterSpacing,
            "letter_spacing letterSpacing LETTER_SPACING",
        ),
        (
            F::ParagraphSpacing,
            "paragraph_spacing paragraphSpacing PARAGRAPH_SPACING",
        ),
        (
            F::ParagraphIndent,
            "paragraph_indent paragraphIndent PARAGRAPH_INDENT",
        ),
        (F::FontFamily, "font_family fontFamily FONT_FAMILY"),
        (F::FontStyle, "font_style fontStyle FONT_STYLE"),
        (F::TextContent, "text text.content characters TEXT_DATA"),
        (
            F::TextColor,
            "text.color text.default_style.color text_color textColor color",
        ),
        (
            F::TextRunColor(3),
            "text.runs[3].color text.runs[3].style.color text.runs.3.color \
             text.runs.3.style.color",
        ),
        (F::Fill(0), "fill fills fill.color background bg fills[0]"),
        (
            F::Fill(12),
            "fills[12] fills.12 fills/12 fills[12].color fills.12.color fills/12.color",
        ),
        (
            F::Stroke(0),
            "stroke strokes stroke.color border_color borderColor strokes[0]",
        ),
        (
            F::Stroke(2),
            "strokes[2] strokes.2 strokes/2 strokes[2].color strokes.2.color \
             strokes/2.color strokes[2].paint.color strokes.2.paint.color \
             strokes/2.paint.color",
        ),
        (
            F::FillStop { paint: 1, stop: 4 },
            "fills[1].stops[4].color fills.1.stops[4].color fills/1.stops[4].color \
             fills[1].stops.4.color fills.1.stops.4.color fills/1.stops.4.color",
        ),
        (
            F::StrokeStop { paint: 1, stop: 4 },
            "strokes[1].stops[4].color strokes.1.stops.4.color strokes/1.stops[4].color \
             strokes[1].paint.stops[4].color strokes[1].paint.stops.4.color \
             strokes.1.paint.stops.4.color strokes/1.paint.stops[4].color",
        ),
    ];

    const PAD_X: &[F] = &[F::PaddingLeft, F::PaddingRight];
    const PAD_Y: &[F] = &[F::PaddingTop, F::PaddingBottom];
    const PADDING: &[F] = &[
        F::PaddingTop,
        F::PaddingRight,
        F::PaddingBottom,
        F::PaddingLeft,
    ];
    const CORNERS: &[F] = &[
        F::CornerRadiusTopLeft,
        F::CornerRadiusTopRight,
        F::CornerRadiusBottomRight,
        F::CornerRadiusBottomLeft,
    ];
    const SHORTHANDS: &[(BindingKeyTarget, &[F], &[&str])] = &[
        (
            BindingKeyTarget::AxisShorthand(PAD_X),
            PAD_X,
            &["padding_x", "paddingX", "padding.x"],
        ),
        (
            BindingKeyTarget::AxisShorthand(PAD_Y),
            PAD_Y,
            &["padding_y", "paddingY", "padding.y"],
        ),
        (
            BindingKeyTarget::AllShorthand(PADDING),
            PADDING,
            &["padding", "auto_layout.padding"],
        ),
        (
            BindingKeyTarget::AllShorthand(CORNERS),
            CORNERS,
            &[
                "corner_radii",
                "corner_radius",
                "cornerRadius",
                "CORNER_RADIUS",
                "radius",
                "rounded",
            ],
        ),
        (
            BindingKeyTarget::AllShorthand(&[F::Width, F::Height]),
            &[F::Width, F::Height],
            &["size"],
        ),
    ];

    const UNKNOWN: &[&str] = &[
        "",
        "Width",
        "FILL",
        " fill",
        "padding.z",
        "corner_radius.center",
        "fill_style",
        "fillsX",
        "fills[0].opacity",
        "fills[0]color",
        "fills[0].paint.color",
        "fills[0].paint.stops[1].color",
        "fills[0].stops",
        "fills[0].stops[1]",
        "fills[0].stops[1].position",
        "fills[0].stops[1].color.r",
        "strokes[0].paint",
        "strokes[0].weight",
        "strokes[0].paint.paint.color",
        "text.runs",
        "text.runs[0]",
        "text.runs[0].font_size",
    ];

    #[test]
    fn every_suggested_name_is_known() {
        for name in BINDING_FIELD_NAMES {
            assert!(binding_key(name).is_some(), "{name}");
        }
        for (field, aliases) in FIELD_ALIASES {
            let mut known = BINDING_FIELD_NAMES.iter();
            assert!(
                known.any(|name| aliases.split_whitespace().any(|own| own == *name))
                    || !matches!(field.value_type(), VariableType::Float),
                "{field:?} has no name to suggest"
            );
        }
    }

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn every_field_alias_maps_to_exactly_its_field() {
        for (field, aliases) in FIELD_ALIASES {
            for alias in aliases.split_whitespace() {
                assert_eq!(
                    binding_key(alias),
                    Some(BindingKeyTarget::Field(*field)),
                    "{alias}"
                );
                for (other, _) in FIELD_ALIASES {
                    assert_eq!(
                        binding_covers_field(alias, *other),
                        other == field,
                        "{alias} vs {other:?}"
                    );
                }
                assert_eq!(
                    effective_binding(&map(&[(alias, "t.x")]), *field),
                    Some("t.x"),
                    "{alias}"
                );
            }
        }
    }

    #[test]
    fn every_shorthand_alias_expands_to_its_fields() {
        for (target, expanded, aliases) in SHORTHANDS {
            for alias in *aliases {
                assert_eq!(binding_key(alias), Some(*target), "{alias}");
                assert_eq!(expand_shorthand_fields(alias), *expanded, "{alias}");
                for (field, _) in FIELD_ALIASES {
                    assert_eq!(
                        binding_covers_field(alias, *field),
                        expanded.contains(field),
                        "{alias} vs {field:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn expansion_is_empty_for_non_shorthand_keys() {
        for alias in FIELD_ALIASES
            .iter()
            .flat_map(|(_, aliases)| aliases.split_whitespace())
        {
            assert!(expand_shorthand_fields(alias).is_empty(), "{alias}");
        }
        for key in UNKNOWN {
            assert!(expand_shorthand_fields(key).is_empty(), "{key}");
        }
    }

    #[test]
    fn unknown_keys_bind_nothing_and_map_is_unchanged() {
        for key in UNKNOWN {
            assert_eq!(binding_key(key), None, "{key}");
        }
        let entries: Vec<(&str, &str)> = UNKNOWN.iter().map(|key| (*key, "t.unknown")).collect();
        let mut fields = map(&entries);
        fields.insert("paddingLeft".to_owned(), "$Space.md ".to_owned());
        let before = fields.clone();
        assert_eq!(effective_binding(&fields, F::Fill(0)), None);
        assert_eq!(
            effective_binding(&fields, F::PaddingLeft),
            Some("$Space.md ")
        );
        assert_eq!(fields, before);
        assert_eq!(effective_binding(&BTreeMap::new(), F::Width), None);
    }

    #[test]
    fn malformed_indexes_are_rejected() {
        let overflow = format!("{}0", usize::MAX);
        for bad in ["", "+1", "-1", " 1", "1 ", "a", "1a", "٣", &overflow] {
            for key in [
                format!("fills[{bad}]"),
                format!("fills[{bad}].color"),
                format!("fills.{bad}.color"),
                format!("fills/{bad}"),
                format!("strokes[{bad}].paint.color"),
                format!("strokes.{bad}"),
                format!("fills[0].stops[{bad}].color"),
                format!("fills[0].stops.{bad}.color"),
                format!("strokes[0].paint.stops[{bad}].color"),
                format!("text.runs[{bad}].color"),
                format!("text.runs.{bad}.color"),
            ] {
                assert_eq!(binding_key(&key), None, "{key}");
            }
        }
        for key in ["fills[1", "fills1", "fills]1[", "fills[[1]]", "strokes(1)"] {
            assert_eq!(binding_key(key), None, "{key}");
        }
    }

    #[test]
    fn padding_prefers_side_then_axis_then_all() {
        let mut fields = map(&[
            ("STACK_PADDING_LEFT", "side"),
            ("padding.x", "axis"),
            ("padding", "all"),
        ]);
        assert_eq!(effective_binding(&fields, F::PaddingLeft), Some("side"));
        assert_eq!(effective_binding(&fields, F::PaddingRight), Some("axis"));
        assert_eq!(effective_binding(&fields, F::PaddingTop), Some("all"));
        fields.remove("STACK_PADDING_LEFT");
        assert_eq!(effective_binding(&fields, F::PaddingLeft), Some("axis"));
        fields.remove("padding.x");
        assert_eq!(effective_binding(&fields, F::PaddingLeft), Some("all"));

        let axis_first = map(&[("auto_layout.padding", "all"), ("paddingY", "axis")]);
        assert_eq!(effective_binding(&axis_first, F::PaddingTop), Some("axis"));
    }

    #[test]
    fn corner_and_width_beat_their_shorthands_in_either_map_order() {
        for shorthand in ["CORNER_RADIUS", "rounded"] {
            let fields = map(&[("bottom_left_radius", "corner"), (shorthand, "all")]);
            assert_eq!(
                effective_binding(&fields, F::CornerRadiusBottomLeft),
                Some("corner")
            );
            assert_eq!(
                effective_binding(&fields, F::CornerRadiusTopLeft),
                Some("all")
            );
        }
        for width in ["WIDTH", "width"] {
            let fields = map(&[("size", "all"), (width, "own")]);
            assert_eq!(effective_binding(&fields, F::Width), Some("own"));
            assert_eq!(effective_binding(&fields, F::Height), Some("all"));
        }
    }

    #[test]
    fn equal_specificity_takes_the_last_key_in_map_order() {
        for (field, keys) in [
            (F::PaddingLeft, ["padding.left", "paddingLeft"]),
            (F::PaddingLeft, ["paddingLeft", "padding_left"]),
            (F::PaddingLeft, ["padding.x", "padding_x"]),
            (F::PaddingLeft, ["auto_layout.padding", "padding"]),
            (F::Gap, ["gap", "item_spacing"]),
            (F::Fill(0), ["fill", "fills[0].color"]),
            (F::CornerRadiusTopLeft, ["cornerRadius", "corner_radius"]),
        ] {
            let forward = map(&[(keys[0], "first"), (keys[1], "last")]);
            let reverse = map(&[(keys[1], "last"), (keys[0], "first")]);
            assert_eq!(effective_binding(&forward, field), Some("last"), "{keys:?}");
            assert_eq!(effective_binding(&reverse, field), Some("last"), "{keys:?}");
        }
    }

    #[test]
    fn stops_and_paints_never_cover_each_other() {
        let fields = map(&[
            ("fills[0].stops[0].color", "fill-stop"),
            ("strokes[0].paint.stops[0].color", "stroke-stop"),
        ]);
        let fill_stop = F::FillStop { paint: 0, stop: 0 };
        let stroke_stop = F::StrokeStop { paint: 0, stop: 0 };
        assert_eq!(effective_binding(&fields, F::Fill(0)), None);
        assert_eq!(effective_binding(&fields, F::Stroke(0)), None);
        assert_eq!(effective_binding(&fields, fill_stop), Some("fill-stop"));
        assert_eq!(effective_binding(&fields, stroke_stop), Some("stroke-stop"));
        assert!(!binding_covers_field("fills[0].color", fill_stop));
        assert!(!binding_covers_field("strokes", stroke_stop));
    }

    #[test]
    fn stroke_weight_does_not_expand_to_borders() {
        let fields = map(&[("stroke_weight", "w")]);
        assert_eq!(effective_binding(&fields, F::StrokeWeight), Some("w"));
        assert_eq!(effective_binding(&fields, F::BorderTopWeight), None);
    }
}
