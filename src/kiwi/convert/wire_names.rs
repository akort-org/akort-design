//! Names given to imported wire records.
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use crate::ir::WireGuid;
use crate::kiwi::schema_table::KiwiValue;

use super::utf::guid_from_kiwi;

/// A named wire record; `rank` is (isSoftDeleted, has library key, record order) and the lowest keeps the name.
#[derive(Debug, Clone, Copy)]
pub(super) struct NamedRecord<'a> {
    pub(super) name: &'a str,
    pub(super) guid: WireGuid,
    pub(super) rank: (bool, bool, u32),
}

fn guid_suffix(guid: WireGuid) -> String {
    format!("-g{}-{}", guid.session_id, guid.local_id)
}

/// Unique names in input order, each mapping back to its raw name through [`wire_name`]; guids must be distinct.
pub(super) fn unique_names(records: &[NamedRecord<'_>]) -> Vec<String> {
    let mut keepers: HashMap<&str, usize> = HashMap::with_capacity(records.len());
    for (idx, record) in records.iter().enumerate() {
        match keepers.entry(record.name) {
            Entry::Occupied(mut best) => {
                if record.rank < records[*best.get()].rank {
                    best.insert(idx);
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(idx);
            }
        }
    }
    keepers.retain(|name, idx| !name.ends_with(&guid_suffix(records[*idx].guid)));

    let mut names: Vec<String> = records.iter().map(|r| r.name.to_owned()).collect();
    let mut to_suffix: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(idx, record)| keepers.get(record.name) != Some(idx))
        .map(|(idx, _)| idx)
        .collect();
    while let Some(idx) = to_suffix.pop() {
        names[idx].push_str(&guid_suffix(records[idx].guid));
        // A generated name can equal a kept raw name; the keeper then gives it up.
        if let Some(keeper) = keepers.remove(names[idx].as_str()) {
            to_suffix.push(keeper);
        }
    }
    names
}

/// The name to write on the wire: `name` without the suffix of this `guid`, if it has one.
pub(super) fn wire_name(name: &str, guid: WireGuid) -> &str {
    name.strip_suffix(guid_suffix(guid).as_str())
        .unwrap_or(name)
}

/// Whether `current` still stands for `raw_name` on the raw record `raw_nc`.
pub(super) fn matches_wire_name(current: &str, raw_nc: &KiwiValue, raw_name: &str) -> bool {
    raw_nc
        .field("guid")
        .and_then(guid_from_kiwi)
        .map_or(current, |guid| wire_name(current, guid))
        == raw_name
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::super::utf::guid_to_kiwi;
    use super::*;

    fn record(name: &str, local_id: u32, rank: (bool, bool, u32)) -> NamedRecord<'_> {
        NamedRecord {
            name,
            guid: WireGuid::new(1, local_id),
            rank,
        }
    }

    fn checked(records: &[NamedRecord<'_>]) -> Vec<String> {
        let names = unique_names(records);
        assert_eq!(names.len(), records.len());
        assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
        for (name, record) in names.iter().zip(records) {
            assert_eq!(wire_name(name, record.guid), record.name);
        }
        names
    }

    #[test]
    fn lowest_rank_keeps_the_name() {
        let names = checked(&[
            record("Sizes", 1, (true, false, 0)),
            record("Sizes", 2, (false, true, 1)),
            record("Sizes", 3, (false, false, 2)),
            record("Sizes", 4, (false, false, 3)),
            record("Other", 5, (true, true, 4)),
        ]);
        assert_eq!(
            names,
            ["Sizes-g1-1", "Sizes-g1-2", "Sizes", "Sizes-g1-4", "Other"]
        );
    }

    #[test]
    fn raw_name_ending_in_its_own_suffix_is_suffixed_again() {
        let names = checked(&[
            record("A-g1-1", 1, (false, false, 0)),
            record("B-g1-1", 2, (false, false, 1)),
        ]);
        assert_eq!(names, ["A-g1-1-g1-1", "B-g1-1"]);
    }

    #[test]
    fn keepers_equal_to_a_generated_name_are_suffixed_until_stable() {
        let names = checked(&[
            record("A", 1, (false, false, 0)),
            record("A", 2, (false, false, 1)),
            record("A-g1-2", 3, (false, false, 2)),
            record("A-g1-2-g1-3", 4, (false, false, 3)),
        ]);
        assert_eq!(names, ["A", "A-g1-2", "A-g1-2-g1-3", "A-g1-2-g1-3-g1-4"]);
    }

    #[test]
    fn many_equal_names_stay_unique() {
        let records: Vec<_> = (0..5_000)
            .map(|i| record("Style", i, (false, false, i)))
            .collect();
        let names = checked(&records);
        assert_eq!(names[0], "Style");
        assert_eq!(names[4_999], "Style-g1-4999");
    }

    #[test]
    fn only_the_own_guid_suffix_is_stripped() {
        let guid = WireGuid::new(1, 2);
        assert_eq!(wire_name("A-g1-2", guid), "A");
        assert_eq!(wire_name("A-g1-2-g1-2", guid), "A-g1-2");
        assert_eq!(wire_name("A-g1-22", guid), "A-g1-22");
        assert_eq!(wire_name("A-g11-2", guid), "A-g11-2");
        assert_eq!(wire_name("A", guid), "A");
    }

    #[test]
    fn raw_match_uses_the_guid_of_the_raw_record() {
        let raw = KiwiValue::Object(BTreeMap::from([(
            "guid".to_owned(),
            guid_to_kiwi(WireGuid::new(1, 2)),
        )]));
        assert!(matches_wire_name("A", &raw, "A"));
        assert!(matches_wire_name("A-g1-2", &raw, "A"));
        assert!(!matches_wire_name("A-g1-3", &raw, "A"));
        assert!(!matches_wire_name("B-g1-2", &raw, "A"));
    }
}
