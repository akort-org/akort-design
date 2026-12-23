//! Stored underline and strikethrough rectangles of texts.

use crate::error::DesignResult;
use crate::ir::{DecorationRect, DecorationTable, WireGuid};
use crate::kiwi::convert::blob_table::{push_budgeted_vec, rows_of};
use crate::kiwi::convert::utf::guid_from_kiwi;
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Adds one entry per stored text layout of `nc`, without rectangles where the text has no decoration.
pub(super) fn capture_decorations(
    nc: &KiwiValue,
    guid: WireGuid,
    decorations: &mut DecorationTable,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let mut scratch = budget.try_reserve(0)?;
    if let Some(text) = nc.field("derivedTextData") {
        let rects = decoration_rects(text, budget, &mut scratch)?;
        decorations.push(&[guid], &rects, budget, reservation)?;
    }
    for entry in rows_of(Some(nc), "derivedSymbolData") {
        let guids = rows_of(entry.field("guidPath"), "guids");
        let Some(text) = entry.field("derivedTextData").filter(|_| !guids.is_empty()) else {
            continue;
        };
        // The derived glyphs of an unreadable path are skipped too, so no text could use the entry.
        let Some(path) = std::iter::once(Some(guid))
            .chain(guids.iter().map(guid_from_kiwi))
            .collect::<Option<Vec<WireGuid>>>()
        else {
            continue;
        };
        let rects = decoration_rects(text, budget, &mut scratch)?;
        decorations.push(&path, &rects, budget, reservation)?;
    }
    Ok(())
}

/// Every rectangle as stored; the recorder reports unusable ones, so a missing number becomes NaN.
fn decoration_rects(
    text: &KiwiValue,
    budget: &RequestMemoryBudget,
    scratch: &mut MemoryReservation,
) -> DesignResult<Vec<DecorationRect>> {
    scratch.resize(0)?;
    let mut out = Vec::new();
    for decoration in rows_of(Some(text), "decorations") {
        let style_id = decoration.field("styleID").and_then(KiwiValue::as_u32);
        for rect in rows_of(Some(decoration), "rects") {
            let side = |name| {
                rect.field(name)
                    .and_then(KiwiValue::as_f32)
                    .unwrap_or(f32::NAN)
            };
            let item = DecorationRect {
                style_id: style_id.unwrap_or(0),
                rect: ["x", "y", "w", "h"].map(side),
            };
            push_budgeted_vec(&mut out, item, budget, scratch)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::DesignError;

    const OWNER: WireGuid = WireGuid {
        session_id: 1,
        local_id: 20,
    };

    fn object<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(fields.map(|(k, v)| (k.to_owned(), v)).into())
    }

    fn guid(guid: WireGuid) -> KiwiValue {
        object([
            ("sessionID", KiwiValue::Uint(guid.session_id)),
            ("localID", KiwiValue::Uint(guid.local_id)),
        ])
    }

    fn decoration(style_id: Option<u32>, rects: &[[f32; 4]]) -> KiwiValue {
        let rects = rects.iter().map(|&[x, y, w, h]| {
            object([
                ("x", KiwiValue::Float(x)),
                ("y", KiwiValue::Float(y)),
                ("w", KiwiValue::Float(w)),
                ("h", KiwiValue::Float(h)),
            ])
        });
        let rects = ("rects", KiwiValue::Array(rects.collect()));
        match style_id {
            Some(id) => object([rects, ("styleID", KiwiValue::Uint(id))]),
            None => object([rects]),
        }
    }

    fn layout(decorations: Vec<KiwiValue>) -> KiwiValue {
        object([("decorations", KiwiValue::Array(decorations))])
    }

    fn sublayer(path: &[WireGuid], text: Option<KiwiValue>) -> KiwiValue {
        let guids = KiwiValue::Array(path.iter().copied().map(guid).collect());
        let path = ("guidPath", object([("guids", guids)]));
        match text {
            Some(text) => object([path, ("derivedTextData", text)]),
            None => object([path]),
        }
    }

    fn capture(nc: &KiwiValue, budget: &RequestMemoryBudget) -> DesignResult<DecorationTable> {
        let mut table = DecorationTable::default();
        let mut reservation = budget.try_reserve(0)?;
        capture_decorations(nc, OWNER, &mut table, budget, &mut reservation)?;
        assert!(reservation.bytes() >= table.heap_bytes());
        table.sort_and_dedup();
        Ok(table)
    }

    #[test]
    fn own_and_sublayer_layouts_get_entries_and_no_decoration_is_an_empty_one() {
        let (a, b, c) = (
            WireGuid::new(9, 1),
            WireGuid::new(9, 2),
            WireGuid::new(9, 3),
        );
        let (first, second) = ([1.5, 20.344, 30.25, 0.7], [1.5, 40.344, 12.0, 0.7]);
        let own = layout(vec![
            decoration(None, &[first, second]),
            decoration(Some(4), &[second]),
        ]);
        let nc = object([
            ("derivedTextData", own),
            (
                "derivedSymbolData",
                KiwiValue::Array(vec![
                    sublayer(&[a, b], Some(layout(vec![decoration(Some(7), &[first])]))),
                    sublayer(&[a], Some(object([]))),
                    sublayer(&[b], Some(layout(vec![]))),
                    sublayer(&[c], None),
                    sublayer(&[], Some(object([]))),
                ]),
            ),
        ]);
        let table = capture(&nc, &RequestMemoryBudget::default()).unwrap();
        assert_eq!(table.len(), 4);
        let rects = |path: &[WireGuid]| table.get(path).map(|run| table.rects(run).to_vec());
        let rect = |style_id, rect| DecorationRect { style_id, rect };
        let own = vec![rect(0, first), rect(0, second), rect(4, second)];
        assert_eq!(rects(&[OWNER]), Some(own));
        assert_eq!(rects(&[OWNER, a, b]), Some(vec![rect(7, first)]));
        assert_eq!(rects(&[OWNER, a]), Some(vec![]));
        assert_eq!(rects(&[OWNER, b]), Some(vec![]));
        assert_eq!(rects(&[OWNER, c]), None);
    }

    #[test]
    fn a_node_without_a_stored_layout_has_no_entry() {
        let table = capture(&object([]), &RequestMemoryBudget::default()).unwrap();
        assert!(table.is_empty());
    }

    #[test]
    fn capture_fails_when_the_budget_is_spent() {
        let nc = object([(
            "derivedTextData",
            layout(vec![decoration(None, &[[0.0, 1.0, 2.0, 3.0]; 64])]),
        )]);
        let error = capture(&nc, &RequestMemoryBudget::new(256)).unwrap_err();
        assert!(matches!(error, DesignError::LimitExceeded { .. }));
    }
}
