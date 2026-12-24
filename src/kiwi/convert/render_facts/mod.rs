//! Stored geometry, stroke outlines and text decoration that only a render-only import keeps.

mod boxes;
mod decorations;

use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{Paint, PaintKind, RenderFacts, SharedStyle, SharedStyleKind, WireGuid};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::component_props::paint_bytes;

const STYLE_PAINTS_ENTRY_BYTES: usize = std::mem::size_of::<(WireGuid, Vec<Paint>)>() + 48;

/// Adds what the nodeChange `nc` of `guid` stores to `facts`, still under raw wire paths.
pub(super) fn capture(
    nc: &KiwiValue,
    guid: WireGuid,
    facts: &mut RenderFacts,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    if nc.field("type").and_then(KiwiValue::as_str) == Some("INSTANCE") {
        let is_complete = nc.field("derivedSymbolData").is_some();
        let instances = &mut facts.instances;
        instances.push(guid, is_complete, budget, reservation)?;
    }
    boxes::capture_boxes(nc, guid, &mut facts.boxes, budget, reservation)?;
    boxes::capture_strokes(nc, guid, &mut facts.derived_strokes, budget, reservation)?;
    decorations::capture_decorations(nc, guid, &mut facts.decorations, budget, reservation)
}

/// The paints of every paint style by the GUID of the style; `names` maps GUIDs to keys of `doc_styles`.
pub(super) fn style_paints(
    doc_styles: &BTreeMap<String, SharedStyle>,
    names: &BTreeMap<WireGuid, String>,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<BTreeMap<WireGuid, Vec<Paint>>> {
    let mut out = BTreeMap::new();
    for (&guid, name) in names {
        let style = doc_styles.get(name).ok_or_else(|| {
            DesignError::Internal(format!(
                "style `{name}` of `{guid}` was named but not imported"
            ))
        })?;
        if style.kind != SharedStyleKind::Paint {
            continue;
        }
        let paints: usize = style
            .paints
            .iter()
            .map(|p| paint_bytes(p) + stop_token_bytes(p))
            .sum();
        reserve_additional(budget, reservation, STYLE_PAINTS_ENTRY_BYTES + paints)?;
        out.insert(guid, style.paints.clone());
    }
    Ok(out)
}

/// Token names of gradient stops, which `paint_bytes` leaves out.
fn stop_token_bytes(paint: &Paint) -> usize {
    match &paint.kind {
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => stops
            .iter()
            .filter_map(|stop| stop.token_ref.as_ref())
            .map(String::len)
            .sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ColorRgba;

    fn style(name: &str, kind: SharedStyleKind, paints: Vec<Paint>) -> (String, SharedStyle) {
        let style = SharedStyle {
            name: name.to_owned(),
            kind,
            paints,
            ..SharedStyle::default()
        };
        (name.to_owned(), style)
    }

    fn solid(token: &str) -> Paint {
        Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::new(0.2, 0.4, 0.6, 1.0),
                token_ref: Some(token.to_owned()),
            },
            ..Paint::default()
        }
    }

    #[test]
    fn style_paints_keeps_paint_styles_by_guid_and_charges_them() {
        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).unwrap();
        let paints = vec![solid("Theme/accent"), solid("Theme/ink")];
        let styles = BTreeMap::from([
            style("Accent", SharedStyleKind::Paint, paints.clone()),
            style("Shadow", SharedStyleKind::Effect, vec![solid("x")]),
        ]);
        let (accent, shadow) = (WireGuid::new(1, 1), WireGuid::new(1, 2));
        let names = BTreeMap::from([(accent, "Accent".to_owned()), (shadow, "Shadow".to_owned())]);

        let out = style_paints(&styles, &names, &budget, &mut res).unwrap();
        assert_eq!(out, BTreeMap::from([(accent, paints)]));
        let held = 2 * std::mem::size_of::<Paint>() + "Theme/accentTheme/ink".len();
        assert!(res.bytes() >= held, "{} < {held}", res.bytes());
    }

    #[test]
    fn style_paints_rejects_a_name_without_a_style() {
        let budget = RequestMemoryBudget::default();
        let mut res = budget.try_reserve(0).unwrap();
        let names = BTreeMap::from([(WireGuid::new(1, 1), "Gone".to_owned())]);
        let error = style_paints(&BTreeMap::new(), &names, &budget, &mut res).unwrap_err();
        assert!(matches!(error, DesignError::Internal(_)), "{error:?}");
        assert!(error.to_string().contains("Gone"), "{error}");
    }

    #[test]
    fn style_paints_fails_when_the_budget_is_spent() {
        let budget = RequestMemoryBudget::new(8);
        let mut res = budget.try_reserve(0).unwrap();
        let styles = BTreeMap::from([style("Accent", SharedStyleKind::Paint, vec![solid("a")])]);
        let names = BTreeMap::from([(WireGuid::new(1, 1), "Accent".to_owned())]);
        let error = style_paints(&styles, &names, &budget, &mut res).unwrap_err();
        assert!(matches!(error, DesignError::LimitExceeded { .. }));
    }
}
