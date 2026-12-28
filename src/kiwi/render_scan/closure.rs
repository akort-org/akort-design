//! Picks the records a render needs from the skeleton of the whole message.
use crate::error::DesignResult;
use crate::ir::WireGuid;
use crate::kiwi::schema_table::{alloc_exact_vec_budgeted, push_budgeted};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::RenderScope;
use super::layer_reach::Item;
use super::page_layers::layers_below;
use super::skeleton::{RecordClass, Skeleton};

/// The records and blobs to copy; both lists are strictly ascending.
#[derive(Debug)]
pub(crate) struct KeptRecords {
    /// `record_order` of every kept record.
    pub(crate) records: Vec<u32>,
    /// Index of every blob that a kept record uses.
    pub(crate) blobs: Vec<u32>,
    /// Index of the target that has no place under a page root, which is why every record was kept.
    pub(crate) unplaced_target: Option<usize>,
    /// What a background blur of a target may see on its page and is not kept, sorted by record.
    pub(crate) layers_below: Vec<Item>,
    layers_res: Option<MemoryReservation>,
    _reservation: MemoryReservation,
}

impl KeptRecords {
    pub(crate) fn contains_record(&self, record_order: u32) -> bool {
        self.records.binary_search(&record_order).is_ok()
    }

    /// Leaves none behind; the reservation covers the list.
    pub(super) fn take_layers_below(
        &mut self,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(Vec<Item>, MemoryReservation)> {
        let reservation = match self.layers_res.take() {
            Some(reservation) => reservation,
            None => budget.try_reserve(0)?,
        };
        Ok((std::mem::take(&mut self.layers_below), reservation))
    }

    pub(crate) fn contains_blob(&self, index: u32) -> bool {
        self.blobs.binary_search(&index).is_ok()
    }
}

/// Selects what `scope` draws and everything that content depends on.
///
/// `Document` keeps every record. So does a target the skeleton cannot place under a page root, exactly as in
/// `roots_of_targets`; [`KeptRecords::unplaced_target`] then names it. The caller checks `records.len()` against `max_node_changes`, so an oversized fallback fails.
pub(crate) fn select_records(
    skeleton: &Skeleton,
    scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<KeptRecords> {
    let RenderScope::Targets {
        targets,
        whole_pages,
        ..
    } = scope
    else {
        return keep_everything(skeleton, None, budget);
    };
    let (seeds, _seeds_res) = match seeds_of_targets(skeleton, targets, whole_pages, budget)? {
        Ok(seeds) => seeds,
        Err(unplaced) => return keep_everything(skeleton, Some(unplaced), budget),
    };

    let mut closure = Closure::new(skeleton, budget)?;
    for &record in skeleton.live_records() {
        if matches!(
            skeleton.node(record).class,
            RecordClass::Document
                | RecordClass::VariableSet
                | RecordClass::Variable
                | RecordClass::Style
        ) {
            closure.keep(record, Mark::Record)?;
        }
    }
    for &seed in &seeds {
        closure.keep(seed, Mark::Subtree)?;
    }
    if !closure.binds
        && let Some(root) = first_binding_root(&closure)?
    {
        closure.keep(root, Mark::Subtree)?;
    }
    let mut kept = closure.finish()?;
    let (below, below_res) = layers_below(skeleton, &seeds, &kept, budget)?;
    kept.layers_below = below;
    kept.layers_res = Some(below_res);
    Ok(kept)
}

fn keep_everything(
    skeleton: &Skeleton,
    unplaced_target: Option<usize>,
    budget: &RequestMemoryBudget,
) -> DesignResult<KeptRecords> {
    let mut reservation = budget.try_reserve(0)?;
    let count = skeleton.nodes.len();
    let mut records: Vec<u32> = alloc_exact_vec_budgeted(count, budget, &mut reservation)?;
    records.extend(skeleton.nodes.iter().map(|node| node.record_order));
    let count = skeleton.blob_ranges.len();
    let mut blobs: Vec<u32> = alloc_exact_vec_budgeted(count, budget, &mut reservation)?;
    blobs.extend((0_u32..).take(count));
    Ok(KeptRecords {
        records,
        blobs,
        unplaced_target,
        layers_below: Vec::new(),
        layers_res: None,
        _reservation: reservation,
    })
}

/// How much of a record is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mark {
    No,
    /// The record without its children.
    Record,
    Subtree,
}

/// The kept records, closed under every rule after each call of [`Closure::keep`].
struct Closure<'a> {
    skeleton: &'a Skeleton,
    budget: &'a RequestMemoryBudget,
    /// By record.
    marks: Vec<Mark>,
    /// A kept scene record uses a variable or a shared style.
    binds: bool,
    reservation: MemoryReservation,
}

impl<'a> Closure<'a> {
    fn new(skeleton: &'a Skeleton, budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        let mut reservation = budget.try_reserve(0)?;
        let count = skeleton.nodes.len();
        let mut marks: Vec<Mark> = alloc_exact_vec_budgeted(count, budget, &mut reservation)?;
        marks.resize(count, Mark::No);
        Ok(Self {
            skeleton,
            budget,
            marks,
            binds: false,
            reservation,
        })
    }

    fn keep(&mut self, record: u32, mark: Mark) -> DesignResult<()> {
        let skeleton = self.skeleton;
        let mut stack_res = self.budget.try_reserve(0)?;
        let mut stack = vec![(record, mark)];
        while let Some((record, mark)) = stack.pop() {
            let before = self.marks[record as usize];
            if before >= mark {
                continue;
            }
            self.marks[record as usize] = mark;
            let mut push = |marks: &[Mark], record: u32, mark: Mark| {
                if marks[record as usize] >= mark {
                    return Ok(());
                }
                let entry = (record, mark);
                push_budgeted(&mut stack, entry, usize::MAX, self.budget, &mut stack_res)
            };
            if before == Mark::No {
                let node = skeleton.node(record);
                self.binds |= node.binds && node.class == RecordClass::Scene;
                if let Some(parent) = skeleton.parent_of(record) {
                    push(&self.marks, parent, Mark::Record)?;
                }
                for &guid in skeleton.refs_of(record) {
                    if let Some(target) = skeleton.live_record(guid) {
                        push(&self.marks, target, Mark::Subtree)?;
                    }
                }
                // The import pairs the layers of both by position, so neither may lack any.
                if let Some(visible) = skeleton.visible_twin(record) {
                    push(&self.marks, visible, Mark::Subtree)?;
                    push(&self.marks, record, Mark::Subtree)?;
                }
            }
            if mark == Mark::Subtree {
                for &child in skeleton.children_of(record) {
                    push(&self.marks, child, Mark::Subtree)?;
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> DesignResult<KeptRecords> {
        let Self {
            skeleton,
            budget,
            marks,
            reservation: marks_res,
            ..
        } = self;
        let mut scratch = budget.try_reserve(0)?;
        let mut reservation = budget.try_reserve(0)?;
        let count = marks.iter().filter(|&&mark| mark != Mark::No).count();
        let mut records: Vec<u32> = alloc_exact_vec_budgeted(count, budget, &mut reservation)?;
        let kept = (0_u32..).zip(&marks).filter(|&(_, &mark)| mark != Mark::No);
        records.extend(kept.map(|(at, _)| at));
        drop((marks, marks_res));

        let count = skeleton.blob_ranges.len();
        let mut used: Vec<bool> = alloc_exact_vec_budgeted(count, budget, &mut scratch)?;
        used.resize(count, false);
        for &record in &records {
            for &blob in skeleton.blob_refs_of(record) {
                // An index beyond the blobs of the file is dangling in a full import too.
                if let Some(used) = used.get_mut(blob as usize) {
                    *used = true;
                }
            }
        }
        let count = used.iter().filter(|&&used| used).count();
        let mut blobs: Vec<u32> = alloc_exact_vec_budgeted(count, budget, &mut reservation)?;
        let kept = (0_u32..).zip(&used).filter(|&(_, &used)| used);
        blobs.extend(kept.map(|(at, _)| at));
        Ok(KeptRecords {
            records,
            blobs,
            unplaced_target: None,
            layers_below: Vec::new(),
            layers_res: None,
            _reservation: reservation,
        })
    }
}

/// The first page root that brings a binding along, for a closure that has none.
///
/// Layout and recording ask whether the document binds anything at all; see `first_bindings_outside`.
fn first_binding_root(closure: &Closure<'_>) -> DesignResult<Option<u32>> {
    let skeleton = closure.skeleton;
    let binds = |&at: &u32| {
        let node = skeleton.node(at);
        node.binds && node.class == RecordClass::Scene
    };
    if !skeleton.live_records().iter().any(binds) {
        return Ok(None);
    }
    let mut order_res = closure.budget.try_reserve(0)?;
    let mut sorted = |records: &mut dyn Iterator<Item = u32>| -> DesignResult<Vec<u32>> {
        let mut out = Vec::new();
        for record in records {
            push_budgeted(&mut out, record, usize::MAX, closure.budget, &mut order_res)?;
        }
        out.sort_by_key(|&at| (skeleton.position_of(at), skeleton.node(at).guid));
        Ok(out)
    };
    // What a root without a binding reaches cannot hold one, so later roots need not visit it again.
    let mut probe = Closure::new(skeleton, closure.budget)?;
    probe.marks.copy_from_slice(&closure.marks);
    let live = skeleton.live_records().iter().copied();
    for page in sorted(&mut live.filter(|&at| skeleton.is_page(at)))? {
        let roots = skeleton.children_of(page).iter().copied();
        let is_scene = |at: u32| skeleton.node(at).class == RecordClass::Scene;
        for root in sorted(&mut roots.filter(|&at| is_scene(at)))? {
            probe.keep(root, Mark::Subtree)?;
            if probe.binds {
                return Ok(Some(root));
            }
        }
    }
    Ok(None)
}

type Seeds = (Vec<u32>, MemoryReservation);

/// The page roots, or whole pages, that hold `targets`; `Err` is the index of one without a place under a page root.
fn seeds_of_targets(
    skeleton: &Skeleton,
    targets: &[&str],
    whole_pages: bool,
    budget: &RequestMemoryBudget,
) -> DesignResult<Result<Seeds, usize>> {
    let names = NodeNames::new(skeleton, budget)?;
    let mut reservation = budget.try_reserve(0)?;
    let mut seeds = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let node = names.find(target);
        if let Some(page) = node.filter(|&at| skeleton.is_page(at)) {
            push_budgeted(&mut seeds, page, usize::MAX, budget, &mut reservation)?;
            continue;
        }
        let mut placed = false;
        let mut place = |(page, root): (u32, u32)| {
            placed = true;
            let seed = if whole_pages { page } else { root };
            push_budgeted(&mut seeds, seed, usize::MAX, budget, &mut reservation)
        };
        // Pages, variables and styles are no nodes of the document, so a name of one falls through.
        if let Some(node) = node.filter(|&at| skeleton.node(at).class == RecordClass::Scene) {
            if let Some(root) = page_root_of(skeleton, node) {
                place(root)?;
            }
        } else {
            for (end, _) in target.match_indices('/') {
                let root = names.find(&target[..end]);
                let root = root.and_then(|at| page_root_of(skeleton, at).filter(|r| r.1 == at));
                if let Some(root) = root {
                    place(root)?;
                }
            }
        }
        if !placed {
            return Ok(Err(index));
        }
    }
    Ok(Ok((seeds, reservation)))
}

/// The page and the page root above `node`, or `node` itself.
fn page_root_of(skeleton: &Skeleton, node: u32) -> Option<(u32, u32)> {
    let mut at = node;
    // A walk longer than the file is a cycle.
    for _ in 0..skeleton.nodes.len() {
        if skeleton.node(at).class != RecordClass::Scene {
            return None;
        }
        let parent = skeleton.parent_of(at)?;
        if skeleton.is_page(parent) {
            return Some((parent, at));
        }
        at = parent;
    }
    None
}

/// Finds records by the `NodeId` a full import gives them.
struct NodeNames<'a> {
    skeleton: &'a Skeleton,
    by_semantic_id: Vec<(&'a str, WireGuid)>,
    _reservation: MemoryReservation,
}

impl<'a> NodeNames<'a> {
    fn new(skeleton: &'a Skeleton, budget: &RequestMemoryBudget) -> DesignResult<Self> {
        let mut reservation = budget.try_reserve(0)?;
        let ids = &skeleton.semantic_ids;
        let mut by_semantic_id: Vec<(&'a str, WireGuid)> =
            alloc_exact_vec_budgeted(ids.len(), budget, &mut reservation)?;
        by_semantic_id.extend(ids.iter().map(|(&guid, id)| (id.as_str(), guid)));
        by_semantic_id.sort_unstable();
        Ok(Self {
            skeleton,
            by_semantic_id,
            _reservation: reservation,
        })
    }

    fn find(&self, name: &str) -> Option<u32> {
        let ids = &self.by_semantic_id;
        if let Ok(at) = ids.binary_search_by_key(&name, |&(id, _)| id) {
            return self.skeleton.live_record(ids[at].1);
        }
        let (session_id, local_id) = name.split_once(':')?;
        let guid = WireGuid::new(session_id.parse().ok()?, local_id.parse().ok()?);
        // Only a node without a semantic id is named after its GUID, and only in the canonical spelling.
        let is_name = guid.to_string() == name && !self.skeleton.semantic_ids.contains_key(&guid);
        self.skeleton.live_record(guid).filter(|_| is_name)
    }
}

#[cfg(test)]
mod tests {
    use super::super::skeleton::tests::fixture::{
        BLOBS, Record, guid, internal_canvas, list, object, scan,
    };
    use super::*;
    use crate::kiwi::schema_table::KiwiValue;

    fn frame(id: u32) -> Record {
        Record::new(id, "FRAME")
    }

    /// The GUIDs kept for `targets`; every live record of these tests is the only one of its GUID.
    fn kept(skeleton: &Skeleton, targets: &[&str], whole_pages: bool) -> Vec<u32> {
        let budget = RequestMemoryBudget::default();
        let scope = RenderScope::Targets {
            targets,
            whole_pages,
            scale: Some(1.0),
        };
        let kept = select_records(skeleton, scope, &budget).unwrap();
        assert_eq!(kept.unplaced_target, None);
        assert_eq!(budget.current_bytes(), kept._reservation.bytes());
        assert!(kept.records.is_sorted_by(|a, b| a < b));
        assert!(kept.blobs.is_sorted_by(|a, b| a < b));
        let mut ids: Vec<_> = kept
            .records
            .iter()
            .map(|&record| skeleton.node(record).guid.local_id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Document `1:0`, pages `1:1` and `1:2`, internal canvas `1:3`, then `records`.
    fn file(records: impl IntoIterator<Item = Record>) -> Skeleton {
        let pages = [
            Record::new(0, "DOCUMENT"),
            Record::new(1, "CANVAS").under(0, "!"),
            Record::new(2, "CANVAS").under(0, "\""),
            internal_canvas(3).under(0, "~"),
        ];
        let budget = RequestMemoryBudget::default();
        scan(pages.into_iter().chain(records), &budget)
    }

    fn two_roots() -> Skeleton {
        file([
            frame(10).under(1, "!"),
            frame(11).under(10, "!"),
            frame(12).under(11, "!").named("deep"),
            frame(20).under(1, "\"").named("card"),
            frame(21).under(20, "!").named("deep"),
            frame(30).under(2, "!"),
        ])
    }

    #[test]
    fn kept_records_answer_only_for_what_they_list() {
        let kept = KeptRecords {
            records: vec![0, 4, 9],
            blobs: vec![2],
            unplaced_target: None,
            layers_below: Vec::new(),
            layers_res: None,
            _reservation: RequestMemoryBudget::new(0).try_reserve(0).unwrap(),
        };
        assert!(kept.contains_record(4) && !kept.contains_record(2));
        assert!(kept.contains_blob(2) && !kept.contains_blob(4));
    }

    #[test]
    fn rule_1_every_form_of_a_target_seeds_its_page_root() {
        let skeleton = two_roots();
        for target in ["1:10", "1:11", "deep", "1:10/anything/below"] {
            assert_eq!(kept(&skeleton, &[target], false), [0, 1, 10, 11, 12]);
        }
        for target in ["card", "deep-g1-21", "card/deep-g1-21"] {
            assert_eq!(kept(&skeleton, &[target], false), [0, 1, 20, 21]);
        }
        let both = kept(&skeleton, &["1:30", "card"], false);
        assert_eq!(both, [0, 1, 2, 20, 21, 30]);
    }

    #[test]
    fn rule_1_a_page_target_or_a_viewport_takes_every_root_of_the_page() {
        let skeleton = two_roots();
        let page = [0, 1, 10, 11, 12, 20, 21];
        assert_eq!(kept(&skeleton, &["1:1"], false), page);
        assert_eq!(kept(&skeleton, &["card"], true), page);
        assert_eq!(kept(&skeleton, &["1:2"], false), [0, 2, 30]);
    }

    #[test]
    fn rule_1_a_target_without_a_place_keeps_the_whole_file() {
        let mut records = vec![frame(10).under(1, "!"), frame(40), frame(50).under(3, "!")];
        records.extend([frame(60).under(61, "!"), frame(61).under(60, "!")]);
        records.extend([
            frame(20).under(1, "\"").named("card"),
            frame(10).under(1, "!"),
        ]);
        let skeleton = file(records);
        let budget = RequestMemoryBudget::default();
        // Missing, detached, internal, cyclic, named after a GUID it does not use, and not canonical.
        for target in [
            "nope", "1:99", "1:40", "1:50", "1:60", "1:20", "01:10", "1:99/x", "",
        ] {
            let scope = RenderScope::Targets {
                targets: &["1:10", target],
                whole_pages: false,
                scale: Some(1.0),
            };
            let kept = select_records(&skeleton, scope, &budget).unwrap();
            assert_eq!(kept.unplaced_target, Some(1), "{target}");
            assert_eq!(kept.records.len(), skeleton.nodes.len(), "{target}");
            assert_eq!(kept.blobs.len(), BLOBS as usize, "{target}");
        }
        let whole = select_records(&skeleton, RenderScope::Document, &budget).unwrap();
        assert_eq!(whole.unplaced_target, None);
        assert_eq!(whole.records, (0..11).collect::<Vec<_>>());
        assert_eq!(whole.blobs, (0..BLOBS).collect::<Vec<_>>());
    }

    #[test]
    fn rules_2_and_3_references_bring_subtrees_but_ancestors_come_alone() {
        let skeleton = file([
            Record::new(10, "INSTANCE").under(1, "!").instance_of(21),
            frame(20).under(2, "!").instance_of(40),
            Record::new(21, "SYMBOL").under(20, "!"),
            Record::new(22, "INSTANCE").under(21, "!").instance_of(30),
            frame(23).under(20, "\""),
            Record::new(30, "SYMBOL").under(3, "!"),
            frame(31).under(30, "!"),
            // Used only by the ancestor `1:20`, whose record is imported like any other.
            Record::new(40, "SYMBOL").under(3, "\""),
            Record::new(41, "SYMBOL").under(3, "#"),
        ]);
        assert_eq!(
            kept(&skeleton, &["1:10"], false),
            [0, 1, 2, 3, 10, 20, 21, 22, 30, 31, 40]
        );
    }

    #[test]
    fn rule_3_a_pattern_paint_brings_the_subtree_of_its_source() {
        let pattern = |source| {
            list([object([
                ("type", KiwiValue::enum_named("PATTERN")),
                ("sourceNodeId", guid(source)),
            ])])
        };
        let run = object([("fillPaints", pattern(40))]);
        let table = object([("symbolOverrides", list([run]))]);
        let records = [
            Record::new(10, "VECTOR")
                .under(1, "!")
                .with("fillPaints", pattern(20)),
            Record::new(11, "VECTOR")
                .under(1, "\"")
                .with("strokePaints", pattern(50)),
            Record::new(12, "INSTANCE")
                .under(1, "#")
                .with("symbolData", table),
            Record::new(13, "VECTOR").under(1, "$").styled(60),
            // A plain frame on the internal canvas, as in the Umcode file.
            frame(20).under(3, "!"),
            Record::new(21, "INSTANCE").under(20, "!").instance_of(30),
            frame(22).under(3, "\""),
            Record::new(30, "SYMBOL").under(3, "#"),
            frame(31).under(30, "!"),
            frame(40).under(3, "$"),
            frame(41).under(40, "!"),
            frame(50).under(2, "!"),
            frame(51).under(50, "!"),
            frame(60)
                .under(3, "%")
                .with("styleType", KiwiValue::enum_named("FILL"))
                .with("fillPaints", pattern(70)),
            frame(70).under(3, "&"),
            frame(71).under(70, "!"),
        ];
        let skeleton = file(records);
        // Styles are always kept, and so is what a style paints with; `1:13` is the first root with a binding.
        let always = [0, 1, 3, 13, 60, 70, 71];
        for (target, own) in [
            ("1:10", &[10, 20, 21, 30, 31][..]),
            ("1:11", &[2, 11, 50, 51][..]),
            ("1:12", &[12, 40, 41][..]),
        ] {
            let mut expected = [&always[..], own].concat();
            expected.sort_unstable();
            assert_eq!(kept(&skeleton, &[target], false), expected, "{target}");
        }
    }

    #[test]
    fn rule_4_every_variable_and_style_stays_unless_removed() {
        let style = |id, kind: &str| frame(id).with("styleType", KiwiValue::enum_named(kind));
        let skeleton = file([
            Record::new(50, "VARIABLE_SET").under(3, "!"),
            Record::new(51, "VARIABLE").under(50, "!"),
            style(52, "FILL").under(3, "\""),
            style(53, "TEXT").under(3, "#"),
            style(53, "TEXT").removed(),
            frame(54).under(3, "$"),
            frame(10).under(1, "!"),
        ]);
        assert_eq!(kept(&skeleton, &["1:10"], false), [0, 1, 3, 10, 50, 51, 52]);
    }

    #[test]
    fn rule_5_a_hidden_duplicate_brings_its_visible_master() {
        let records = |used| {
            [
                Record::new(10, "INSTANCE").under(1, "!").instance_of(used),
                Record::new(30, "SYMBOL").under(3, "!").named("card"),
                frame(31).under(30, "!"),
                frame(32).under(30, "\""),
                Record::new(20, "SYMBOL").under(2, "!").named("card"),
                frame(21).under(20, "!"),
                Record::new(25, "SYMBOL").under(2, "\"").named("card"),
            ]
        };
        let all = [0, 1, 2, 3, 10, 20, 21, 30, 31, 32];
        assert_eq!(kept(&file(records(30)), &["1:10"], false), all);
        // A layer of the duplicate brings the rest of it too: the import pairs layers by position.
        assert_eq!(kept(&file(records(31)), &["1:10"], false), all);
        let visible_only = [0, 1, 2, 10, 20, 21];
        assert_eq!(kept(&file(records(20)), &["1:10"], false), visible_only);
    }

    #[test]
    fn rule_6_a_scope_without_bindings_takes_the_first_root_that_has_one() {
        let style = frame(50).with("styleType", KiwiValue::enum_named("FILL"));
        let roots = [
            style.under(3, "!").styled(50),
            frame(10).under(1, "$"),
            frame(20).under(1, "\""),
            // Stored before `1:21`, but after it on the page.
            frame(22).under(1, "#").styled(50),
            Record::new(21, "INSTANCE").under(1, "\"").instance_of(30),
            frame(23).under(2, "!").styled(50),
            Record::new(30, "SYMBOL").under(3, "\""),
            frame(31).under(30, "!").styled(50),
        ];
        let skeleton = file(roots.clone());
        assert_eq!(
            kept(&skeleton, &["1:10"], false),
            [0, 1, 3, 10, 21, 30, 31, 50]
        );
        assert_eq!(kept(&skeleton, &["1:22"], false), [0, 1, 3, 22, 50]);

        let unbound = file(roots.into_iter().take(3));
        assert_eq!(kept(&unbound, &["1:10"], false), [0, 1, 3, 10, 50]);
    }

    #[test]
    fn rule_7_only_blobs_of_kept_records_stay() {
        let skeleton = file([
            Record::new(10, "VECTOR").under(1, "!").drawn_with(6),
            Record::new(11, "VECTOR").under(10, "!").drawn_with(2),
            Record::new(12, "VECTOR")
                .under(10, "\"")
                .drawn_with(BLOBS + 1),
            Record::new(20, "VECTOR").under(1, "\"").drawn_with(4),
        ]);
        let budget = RequestMemoryBudget::default();
        let scope = RenderScope::Targets {
            targets: &["1:11"],
            whole_pages: false,
            scale: Some(1.0),
        };
        let kept = select_records(&skeleton, scope, &budget).unwrap();
        assert_eq!(kept.blobs, [2, 6]);
    }

    #[test]
    fn a_pruned_first_duplicate_still_decides_the_id_of_the_second() {
        let skeleton = two_roots();
        assert_eq!(kept(&skeleton, &["deep-g1-21"], false), [0, 1, 20, 21]);
        let id = |local_id| skeleton.semantic_ids[&WireGuid::new(1, local_id)].as_str();
        assert_eq!((id(12), id(21)), ("deep", "deep-g1-21"));
    }

    #[test]
    fn only_the_last_record_of_a_guid_is_kept() {
        let skeleton = file([
            frame(10).under(2, "!"),
            frame(10).under(1, "!"),
            frame(11).under(10, "!"),
            frame(11).removed(),
        ]);
        let budget = RequestMemoryBudget::default();
        let scope = RenderScope::Targets {
            targets: &["1:10"],
            whole_pages: false,
            scale: Some(1.0),
        };
        let kept = select_records(&skeleton, scope, &budget).unwrap();
        assert_eq!(kept.records, [0, 1, 5]);
    }
}
