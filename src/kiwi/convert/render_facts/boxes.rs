//! Stored boxes and stroke outlines of instance sublayers, and the scales of instances.

use crate::error::DesignResult;
use crate::ir::{DerivedStrokeOutline, DerivedStrokeTable, StoredBoxTable, WireGuid};
use crate::kiwi::convert::blob_table::{
    finite_transform, is_finite_vector, push_budgeted_vec, rows_of,
};
use crate::kiwi::convert::utf::{guid_from_kiwi, matrix_from_kiwi, vector_from_kiwi};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Adds the size and transform that each `derivedSymbolData` row of the instance `nc` states, and its scale.
///
/// A row without either names a layer that kept its own box. If no row states one, a single empty entry
/// tells this instance from one the file stores nothing about. A factor that cannot scale anything is added
/// too, so that the layout reports it.
pub(super) fn capture_boxes(
    nc: &KiwiValue,
    guid: WireGuid,
    boxes: &mut StoredBoxTable,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let factor = nc
        .field("symbolData")
        .and_then(|data| data.field("uniformScaleFactor"))
        .and_then(KiwiValue::as_f32);
    if let Some(factor) = factor
        && factor != 1.0
    {
        boxes.push_scale(guid, factor, budget, reservation)?;
    }
    let master = master_of(nc);
    let mut path = vec![guid];
    let mut captured = false;
    let mut without_box = None;
    for row in rows_of(Some(nc), "derivedSymbolData") {
        if !read_layer_path(row, master, &mut path) {
            continue;
        }
        let size = row
            .field("size")
            .and_then(vector_from_kiwi)
            .filter(is_finite_vector)
            .map(|(width, height)| [width, height]);
        let transform = row
            .field("transform")
            .and_then(matrix_from_kiwi)
            .filter(|t| finite_transform(*t) == *t)
            .map(|t| [t.m00, t.m01, t.m02, t.m10, t.m11, t.m12]);
        if size.is_none() && transform.is_none() {
            without_box = Some(row);
            continue;
        }
        boxes.push(&path, size, transform, budget, reservation)?;
        captured = true;
    }
    if !captured
        && let Some(row) = without_box
        && read_layer_path(row, master, &mut path)
    {
        boxes.push(&path, None, None, budget, reservation)?;
    }
    Ok(())
}

/// Adds the stroke outlines of each `derivedSymbolData` row of the instance `nc` that has the field.
///
/// An empty list says that the stroke covers nothing. An outline that names no blob gets the index `u32::MAX`,
/// which no blob has, so the recorder reports it as missing.
pub(super) fn capture_strokes(
    nc: &KiwiValue,
    guid: WireGuid,
    strokes: &mut DerivedStrokeTable,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let master = master_of(nc);
    let mut path = vec![guid];
    let mut scratch = budget.try_reserve(0)?;
    let mut outlines = Vec::new();
    for row in rows_of(Some(nc), "derivedSymbolData") {
        let stored = row.field("strokeGeometry").and_then(KiwiValue::as_array);
        let Some(stored) = stored.filter(|_| read_layer_path(row, master, &mut path)) else {
            continue;
        };
        outlines.clear();
        for outline in stored {
            let blob = outline.field("commandsBlob").and_then(KiwiValue::as_u32);
            let rule = outline.field("windingRule").and_then(KiwiValue::as_str);
            let item = DerivedStrokeOutline {
                commands_blob: blob.unwrap_or(u32::MAX),
                even_odd: rule == Some("ODD"),
            };
            push_budgeted_vec(&mut outlines, item, budget, &mut scratch)?;
        }
        strokes.push(&path, &outlines, budget, reservation)?;
    }
    Ok(())
}

/// The component of the instance `nc`.
fn master_of(nc: &KiwiValue) -> Option<WireGuid> {
    nc.field("symbolData")
        .and_then(|data| data.field("symbolID"))
        .and_then(guid_from_kiwi)
}

/// Like [`read_path`], but false also for a row of the master itself, which repeats the record of the instance.
fn read_layer_path(row: &KiwiValue, master: Option<WireGuid>, path: &mut Vec<WireGuid>) -> bool {
    read_path(row, path) && (path.len() != 2 || master != Some(path[1]))
}

/// Puts the `guidPath` of `row` behind the instance that `path` starts with; false if it has none.
///
/// An unset GUID stays in the path, so the import reports it as unresolved.
fn read_path(row: &KiwiValue, path: &mut Vec<WireGuid>) -> bool {
    let guids = rows_of(row.field("guidPath"), "guids");
    path.truncate(1);
    path.extend(guids.iter().map_while(guid_from_kiwi));
    !guids.is_empty() && path.len() == guids.len() + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::DesignError;
    use crate::ir::Transform2D;
    use crate::kiwi::convert::utf::{guid_to_kiwi, matrix_to_kiwi, vector_to_kiwi};

    type Fields = Vec<(&'static str, KiwiValue)>;

    fn g(local: u32) -> WireGuid {
        WireGuid::new(1, local)
    }

    fn object(fields: Fields) -> KiwiValue {
        let owned = fields.into_iter().map(|(k, v)| (k.to_owned(), v));
        KiwiValue::Object(owned.collect())
    }

    fn row(path: &[u32], mut fields: Fields) -> KiwiValue {
        let guids = path.iter().map(|&local| guid_to_kiwi(g(local))).collect();
        let path = object(vec![("guids", KiwiValue::Array(guids))]);
        fields.push(("guidPath", path));
        object(fields)
    }

    fn at(m02: f32) -> Transform2D {
        Transform2D {
            m02,
            ..Transform2D::identity()
        }
    }

    /// An instance of component 10 with a `uniformScaleFactor`, if any.
    fn instance(factor: Option<f32>, rows: Vec<KiwiValue>) -> KiwiValue {
        let mut data = vec![("symbolID", guid_to_kiwi(g(10)))];
        data.extend(factor.map(|factor| ("uniformScaleFactor", KiwiValue::Float(factor))));
        object(vec![
            ("symbolData", object(data)),
            ("derivedSymbolData", KiwiValue::Array(rows)),
        ])
    }

    fn capture_from(nc: &KiwiValue, budget: &RequestMemoryBudget) -> DesignResult<StoredBoxTable> {
        let mut boxes = StoredBoxTable::default();
        let mut reservation = budget.try_reserve(0)?;
        capture_boxes(nc, g(50), &mut boxes, budget, &mut reservation)?;
        assert!(reservation.bytes() >= boxes.heap_bytes());
        boxes.sort_and_dedup();
        Ok(boxes)
    }

    fn capture(rows: Vec<KiwiValue>, budget: &RequestMemoryBudget) -> DesignResult<StoredBoxTable> {
        capture_from(&instance(None, rows), budget)
    }

    fn strokes_of(
        rows: Vec<KiwiValue>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<DerivedStrokeTable> {
        let mut strokes = DerivedStrokeTable::default();
        let mut reservation = budget.try_reserve(0)?;
        let nc = instance(None, rows);
        capture_strokes(&nc, g(50), &mut strokes, budget, &mut reservation)?;
        assert!(reservation.bytes() >= strokes.heap_bytes());
        strokes.sort_and_dedup();
        Ok(strokes)
    }

    fn stroke_geometry(outlines: Vec<Fields>) -> Fields {
        let outlines = outlines.into_iter().map(object).collect();
        vec![("strokeGeometry", KiwiValue::Array(outlines))]
    }

    fn outline(blob: u32, rule: &str) -> Fields {
        vec![
            ("commandsBlob", KiwiValue::Uint(blob)),
            ("windingRule", KiwiValue::enum_named(rule)),
        ]
    }

    fn stored(commands_blob: u32, even_odd: bool) -> DerivedStrokeOutline {
        DerivedStrokeOutline {
            commands_blob,
            even_odd,
        }
    }

    #[test]
    fn size_and_transform_are_captured_separately() {
        let budget = RequestMemoryBudget::default();
        let rows = vec![
            row(&[11], vec![("size", vector_to_kiwi(4.0, 5.0))]),
            row(&[12, 13], vec![("transform", matrix_to_kiwi(at(7.0)))]),
            row(&[14], vec![]),
            row(&[], vec![("size", vector_to_kiwi(1.0, 1.0))]),
            row(&[10], vec![("size", vector_to_kiwi(2.0, 2.0))]),
        ];
        let boxes = capture(rows, &budget).unwrap();
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes.lookup(&[g(50), g(11)]), (Some([4.0, 5.0]), None));
        let moved = Some([1.0, 0.0, 7.0, 0.0, 1.0, 0.0]);
        assert_eq!(boxes.lookup(&[g(50), g(12), g(13)]), (None, moved));
    }

    #[test]
    fn a_value_that_is_not_finite_is_not_stated() {
        let budget = RequestMemoryBudget::default();
        let rows = vec![
            row(
                &[11],
                vec![
                    ("size", vector_to_kiwi(f32::NAN, 5.0)),
                    ("transform", matrix_to_kiwi(at(3.0))),
                ],
            ),
            row(
                &[12],
                vec![
                    ("size", vector_to_kiwi(6.0, 5.0)),
                    ("transform", matrix_to_kiwi(at(f32::INFINITY))),
                ],
            ),
        ];
        let boxes = capture(rows, &budget).unwrap();
        let moved = Some([1.0, 0.0, 3.0, 0.0, 1.0, 0.0]);
        assert_eq!(boxes.lookup(&[g(50), g(11)]), (None, moved));
        assert_eq!(boxes.lookup(&[g(50), g(12)]), (Some([6.0, 5.0]), None));
    }

    #[test]
    fn rows_without_any_box_leave_one_empty_entry() {
        let budget = RequestMemoryBudget::default();
        let rows = vec![row(&[11], vec![]), row(&[12], vec![])];
        let boxes = capture(rows, &budget).unwrap();
        assert_eq!(boxes.len(), 1);
        let kept = boxes.get(&[g(50), g(12)]).unwrap();
        assert_eq!((kept.size, kept.transform), (None, None));
        assert!(capture(Vec::new(), &budget).unwrap().is_empty());
    }

    #[test]
    fn a_spent_budget_is_an_error() {
        let rows = vec![row(&[11], vec![("size", vector_to_kiwi(4.0, 5.0))])];
        let error = capture(rows, &RequestMemoryBudget::new(8)).unwrap_err();
        assert!(matches!(error, DesignError::LimitExceeded { .. }));
    }

    #[test]
    fn a_scale_is_captured_unless_it_changes_nothing() {
        let budget = RequestMemoryBudget::default();
        // An avatar whose only row states neither size nor transform.
        let rows = vec![row(&[11], vec![("fillGeometry", KiwiValue::Array(vec![]))])];
        let boxes = capture_from(&instance(Some(0.75), rows), &budget).unwrap();
        let scale = boxes.scales()[0];
        assert_eq!((scale.instance, scale.factor), (g(50), 0.75));
        assert_eq!((boxes.scales().len(), boxes.len()), (1, 1));
        let marker = boxes.get(&[g(50), g(11)]).unwrap();
        assert_eq!((marker.size, marker.transform), (None, None));

        for factor in [None, Some(1.0)] {
            let boxes = capture_from(&instance(factor, Vec::new()), &budget).unwrap();
            assert!(boxes.is_empty(), "{factor:?}");
        }
        for factor in [f32::NAN, 0.0, -2.0] {
            let boxes = capture_from(&instance(Some(factor), Vec::new()), &budget).unwrap();
            assert_eq!(boxes.scales()[0].factor.to_bits(), factor.to_bits());
            assert!(!boxes.scales()[0].is_usable(), "{factor}");
        }
    }

    #[test]
    fn stroke_outlines_keep_their_order_and_rule() {
        let budget = RequestMemoryBudget::default();
        let rows = vec![
            row(
                &[11],
                stroke_geometry(vec![outline(7, "ODD"), outline(3, "NONZERO")]),
            ),
            row(&[12, 13], stroke_geometry(vec![outline(5, "NONZERO")])),
            row(&[14], stroke_geometry(vec![])),
            row(&[15], vec![("size", vector_to_kiwi(1.0, 1.0))]),
            row(&[10], stroke_geometry(vec![outline(9, "ODD")])),
            row(&[], stroke_geometry(vec![outline(9, "ODD")])),
        ];
        let strokes = strokes_of(rows, &budget).unwrap();
        assert_eq!(strokes.len(), 3);
        let both = [stored(7, true), stored(3, false)];
        assert_eq!(strokes.lookup(&[g(50), g(11)]), Some(&both[..]));
        let nested = strokes.lookup(&[g(50), g(12), g(13)]);
        assert_eq!(nested, Some(&[stored(5, false)][..]));
        assert_eq!(strokes.lookup(&[g(50), g(14)]), Some(&[][..]));
        for absent in [15, 10] {
            assert_eq!(strokes.lookup(&[g(50), g(absent)]), None, "{absent}");
        }
    }

    #[test]
    fn an_outline_without_a_blob_index_stays_as_one_no_blob_has() {
        let budget = RequestMemoryBudget::default();
        let without_blob = vec![("windingRule", KiwiValue::enum_named("ODD"))];
        let geometry = stroke_geometry(vec![without_blob, outline(2, "NONZERO")]);
        let strokes = strokes_of(vec![row(&[11], geometry)], &budget).unwrap();
        let kept = [stored(u32::MAX, true), stored(2, false)];
        assert_eq!(strokes.lookup(&[g(50), g(11)]), Some(&kept[..]));
    }

    #[test]
    fn a_spent_budget_is_an_error_for_strokes_and_scales() {
        let budget = RequestMemoryBudget::new(8);
        let empty = vec![row(&[11], stroke_geometry(vec![]))];
        let full = vec![row(&[11], stroke_geometry(vec![outline(1, "ODD")]))];
        for rows in [empty, full] {
            let error = strokes_of(rows, &budget).unwrap_err();
            assert!(matches!(error, DesignError::LimitExceeded { .. }));
        }
        let error = capture_from(&instance(Some(0.5), Vec::new()), &budget).unwrap_err();
        assert!(matches!(error, DesignError::LimitExceeded { .. }));
        assert_eq!(budget.current_bytes(), 0);
    }
}
