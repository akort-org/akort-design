//! Every place of a document outside its variables that names a colour variable.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, ColorRgba, LayerVisualOverride, NodeRecord, OverrideValue, Paint, PaintKind,
    SharedStyle, StoredStyleColor, VisualField,
};

fn read_fields(visual: &LayerVisualOverride, each: &mut dyn FnMut(&VisualField)) {
    visual.fields().iter().for_each(each);
}

fn edit_fields(visual: &mut LayerVisualOverride, each: &mut dyn FnMut(&mut VisualField)) {
    let mut fields = visual.fields().to_vec();
    fields.iter_mut().for_each(each);
    *visual = LayerVisualOverride::new(fields);
}

/// One walk for reading and one for writing, so that both reach the same places.
macro_rules! walks {
    ($name:ident, $fields:ident, [$($m:tt)?]) => {
        pub(super) mod $name {
            use super::*;

            /// Gets a reference, and the colour and opacity beside it where that is a solid paint.
            type Visit<'v> =
                dyn FnMut(&$($m)? String, Option<(&$($m)? ColorRgba, &$($m)? f32)>) + 'v;

            fn in_paint(paint: &$($m)? Paint, visit: &mut Visit<'_>) {
                match &$($m)? paint.kind {
                    PaintKind::Solid { color, token_ref: Some(token) } => {
                        visit(token, Some((color, &$($m)? paint.opacity)));
                    }
                    PaintKind::GradientLinear { stops, .. }
                    | PaintKind::GradientRadial { stops, .. }
                    | PaintKind::GradientAngular { stops, .. }
                    | PaintKind::GradientDiamond { stops, .. } => {
                        for stop in stops {
                            if let Some(token) = &$($m)? stop.token_ref {
                                visit(token, None);
                            }
                        }
                    }
                    _ => {}
                }
            }

            fn in_visual(visual: &$($m)? LayerVisualOverride, visit: &mut Visit<'_>) {
                $fields(visual, &mut |field| match field {
                    VisualField::Effects(effects) => {
                        for effect in effects {
                            if let Some(token) = &$($m)? effect.color_token {
                                visit(token, None);
                            }
                        }
                    }
                    VisualField::TextRuns(runs) => {
                        for run in runs {
                            if let Some(color) = &$($m)? run.color
                                && let Some(token) = &$($m)? color.token
                            {
                                visit(token, None);
                            }
                        }
                    }
                    VisualField::TextStyleOverrides(rows) => {
                        for (_, row) in rows {
                            if let Some(token) = &$($m)? row.color_token {
                                visit(token, None);
                            }
                        }
                    }
                    // `Bindings` holds fields of `variableConsumptionMap`, and none of those is a colour.
                    _ => {}
                });
            }

            pub(in crate::kiwi::convert) fn in_rows(
                rows: &$($m)? BTreeMap<u32, StoredStyleColor>,
                visit: &mut Visit<'_>,
            ) {
                for (_, row) in rows {
                    if let Some(token) = &$($m)? row.color_token {
                        visit(token, None);
                    }
                }
            }

            pub(in crate::kiwi::convert) fn in_node(
                node: &$($m)? NodeRecord,
                visit: &mut Visit<'_>,
            ) {
                for paint in &$($m)? node.fills {
                    in_paint(paint, visit);
                }
                for stroke in &$($m)? node.strokes {
                    in_paint(&$($m)? stroke.paint, visit);
                }
                for effect in &$($m)? node.effects {
                    if let Some(token) = &$($m)? effect.color_token {
                        visit(token, None);
                    }
                }
                if let Some(text) = &$($m)? node.text {
                    if let Some(token) = &$($m)? text.default_style.color_token {
                        visit(token, None);
                    }
                    for run in &$($m)? text.runs {
                        if let Some(token) = &$($m)? run.style.color_token {
                            visit(token, None);
                        }
                    }
                }
                if let Some(rows) = &$($m)? node.text_style_overrides {
                    in_rows(rows, visit);
                }
                for (_, token) in &$($m)? node.variable_bindings.fields {
                    visit(token, None);
                }
                for own in &$($m)? node.instance_overrides {
                    match &$($m)? own.value {
                        OverrideValue::Fills(paints) | OverrideValue::StrokePaints(paints) => {
                            for paint in paints {
                                in_paint(paint, visit);
                            }
                        }
                        OverrideValue::Layer(layer) => {
                            if let Some(visual) = &$($m)? layer.visual {
                                in_visual(visual, visit);
                            }
                        }
                        _ => {}
                    }
                }
            }

            fn in_style(style: &$($m)? SharedStyle, visit: &mut Visit<'_>) {
                for paint in &$($m)? style.paints {
                    in_paint(paint, visit);
                }
                for effect in &$($m)? style.effects {
                    if let Some(token) = &$($m)? effect.color_token {
                        visit(token, None);
                    }
                }
                if let Some(text) = &$($m)? style.text_style
                    && let Some(token) = &$($m)? text.color_token
                {
                    visit(token, None);
                }
            }

            pub(in crate::kiwi::convert) fn in_styles(
                doc: &$($m)? AkDesignDocument,
                visit: &mut Visit<'_>,
            ) {
                for (_, style) in &$($m)? doc.styles {
                    in_style(style, visit);
                }
            }
        }
    };
}

walks!(read, read_fields, []);
walks!(write, edit_fields, [mut]);
