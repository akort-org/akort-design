//! Stored sizes and transforms of nodes and instance sublayers.

use crate::error::DesignResult;
use crate::ir::{StoredBoxTable, WireGuid};
use crate::kiwi::convert::blob_table::{finite_transform, is_finite_vector, rows_of};
use crate::kiwi::convert::utf::{guid_from_kiwi, matrix_from_kiwi, vector_from_kiwi};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Adds the size and transform that each `derivedSymbolData` row of the instance `nc` states.
///
/// A row without either names a layer that kept its own box. If no row states one, a single empty entry
/// tells this instance from one the file stores nothing about.
pub(super) fn capture_boxes(
    nc: &KiwiValue,
    guid: WireGuid,
    boxes: &mut StoredBoxTable,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let master = nc
        .field("symbolData")
        .and_then(|data| data.field("symbolID"))
        .and_then(guid_from_kiwi);
    let mut path = vec![guid];
    let mut captured = false;
    let mut without_box = None;
    for row in rows_of(Some(nc), "derivedSymbolData") {
        // A row for the master itself repeats the record of the instance.
        if !read_path(row, &mut path) || (path.len() == 2 && master == Some(path[1])) {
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
        && read_path(row, &mut path)
    {
        boxes.push(&path, None, None, budget, reservation)?;
    }
    Ok(())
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

    fn capture(rows: Vec<KiwiValue>, budget: &RequestMemoryBudget) -> DesignResult<StoredBoxTable> {
        let data = object(vec![("symbolID", guid_to_kiwi(g(10)))]);
        let nc = object(vec![
            ("symbolData", data),
            ("derivedSymbolData", KiwiValue::Array(rows)),
        ]);
        let mut boxes = StoredBoxTable::default();
        let mut reservation = budget.try_reserve(0)?;
        capture_boxes(&nc, g(50), &mut boxes, budget, &mut reservation)?;
        assert!(reservation.bytes() >= boxes.heap_bytes());
        boxes.sort_and_dedup();
        Ok(boxes)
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
}
