use super::*;
use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};

const MIB: usize = 1024 * 1024;
const MOVE: [f32; 6] = [1.0, 0.0, 5.0, 0.0, 1.0, 6.0];

fn path(ids: &[u32]) -> Vec<WireGuid> {
    ids.iter().map(|&id| WireGuid::new(1, id)).collect()
}

fn rect(style_id: u32, x: f32) -> DecorationRect {
    DecorationRect {
        style_id,
        rect: [x, 1.0, 2.0, 3.0],
    }
}

fn outline(commands_blob: u32) -> DerivedStrokeOutline {
    DerivedStrokeOutline {
        commands_blob,
        even_odd: commands_blob % 2 == 1,
    }
}

struct Fixture {
    budget: RequestMemoryBudget,
    reservation: MemoryReservation,
    facts: RenderFacts,
}

impl Fixture {
    fn new(limit: usize) -> Self {
        let budget = RequestMemoryBudget::new(limit);
        Self {
            reservation: budget.try_reserve(0).unwrap(),
            budget,
            facts: RenderFacts::default(),
        }
    }

    fn push_box(
        &mut self,
        ids: &[u32],
        size: Option<[f32; 2]>,
        transform: Option<[f32; 6]>,
    ) -> DesignResult<()> {
        let (budget, reservation) = (&self.budget, &mut self.reservation);
        let boxes = &mut self.facts.boxes;
        boxes.push(&path(ids), size, transform, budget, reservation)
    }

    fn push_scale(&mut self, id: u32, factor: f32) -> DesignResult<()> {
        let (budget, reservation) = (&self.budget, &mut self.reservation);
        let boxes = &mut self.facts.boxes;
        boxes.push_scale(WireGuid::new(1, id), factor, budget, reservation)
    }

    fn push_rects(&mut self, ids: &[u32], rects: &[DecorationRect]) -> DesignResult<()> {
        let (budget, reservation) = (&self.budget, &mut self.reservation);
        let decorations = &mut self.facts.decorations;
        decorations.push(&path(ids), rects, budget, reservation)
    }

    fn push_outlines(
        &mut self,
        ids: &[u32],
        outlines: &[DerivedStrokeOutline],
    ) -> DesignResult<()> {
        let (budget, reservation) = (&self.budget, &mut self.reservation);
        let strokes = &mut self.facts.derived_strokes;
        strokes.push(&path(ids), outlines, budget, reservation)
    }
}

fn message(budget: &RequestMemoryBudget) -> RetainedMessage {
    let mut builder = RetainedMessageBuilder::new(budget).unwrap();
    builder.push_record(b"first").unwrap();
    builder.push_record(b"second").unwrap();
    builder.finish().unwrap()
}

#[test]
fn lookup_goes_from_the_outermost_path_to_the_leaf() {
    let mut fixture = Fixture::new(MIB);
    for ids in [&[3][..], &[1, 2, 3], &[2, 3]] {
        let size = Some([ids.len() as f32, 0.0]);
        fixture.push_box(ids, size, Some(MOVE)).unwrap();
        fixture
            .push_rects(ids, &[rect(ids.len() as u32, 0.0)])
            .unwrap();
        fixture
            .push_outlines(ids, &[outline(ids.len() as u32)])
            .unwrap();
    }
    let RenderFacts {
        boxes,
        decorations,
        derived_strokes,
        ..
    } = &mut fixture.facts;
    assert_eq!(DerivedStrokeTable::default().lookup(&path(&[3])), None);
    assert!(derived_strokes.sort_and_dedup().is_empty());
    assert_eq!(derived_strokes.len(), 3);
    assert!(boxes.sort_and_dedup().is_empty());
    assert!(decorations.sort_and_dedup().is_empty());
    assert_eq!((boxes.len(), decorations.len()), (3, 3));
    for (trail, found) in [
        (&[1, 2, 3][..], 3),
        (&[9, 2, 3], 2),
        (&[2, 3], 2),
        (&[1, 3], 1),
        (&[3], 1),
    ] {
        let trail = path(trail);
        let size = Some([found as f32, 0.0]);
        assert_eq!(boxes.lookup(&trail), (size, Some(MOVE)));
        let rects = decorations.lookup(&trail);
        assert_eq!(rects, Some(&[rect(found, 0.0)][..]));
        let outlines = derived_strokes.lookup(&trail);
        assert_eq!(outlines, Some(&[outline(found)][..]));
    }
    for missing in [&[][..], &[1], &[1, 2], &[3, 4]] {
        let trail = path(missing);
        assert_eq!(boxes.lookup(&trail), (None, None));
        assert_eq!(decorations.lookup(&trail), None);
        assert_eq!(derived_strokes.lookup(&trail), None);
    }
    assert!(boxes.get(&path(&[2, 3])).is_some());
    assert!(boxes.get(&path(&[1, 3])).is_none());
    assert!(decorations.get(&path(&[1, 3])).is_none());
    let sorted: Vec<_> = boxes.entries().map(|(path, _)| path.to_vec()).collect();
    assert_eq!(sorted, [path(&[1, 2, 3]), path(&[2, 3]), path(&[3])]);
    assert_eq!(decorations.entries().count(), 3);
    assert_eq!(derived_strokes.entries().count(), 3);
}

#[test]
fn size_and_transform_fall_back_separately() {
    let mut fixture = Fixture::new(MIB);
    fixture.push_box(&[1, 2], Some([4.0, 5.0]), None).unwrap();
    fixture
        .push_box(&[2], Some([1.0, 1.0]), Some(MOVE))
        .unwrap();
    let boxes = &mut fixture.facts.boxes;
    boxes.sort_and_dedup();
    let both = (Some([4.0, 5.0]), Some(MOVE));
    assert_eq!(boxes.lookup(&path(&[1, 2])), both);
}

#[test]
fn only_the_instances_around_the_one_that_states_a_value_scale_it() {
    let mut fixture = Fixture::new(MIB);
    fixture.push_scale(2, 2.0).unwrap();
    fixture.push_scale(1, 1.25).unwrap();
    let (size, turned) = ([4.0, 8.0], [0.0, -1.0, 4.0, 1.0, 0.0, 8.0]);
    for ids in [&[1, 2, 3][..], &[2, 4], &[5], &[6]] {
        fixture.push_box(ids, Some(size), Some(turned)).unwrap();
    }
    fixture.push_box(&[1, 2, 6], Some(size), None).unwrap();
    let boxes = &mut fixture.facts.boxes;
    assert!(boxes.sort_and_dedup().is_empty());
    for (layer, size_scale, offset_scale) in
        [(3, 1.0, 1.0), (4, 1.25, 1.25), (5, 2.5, 2.5), (6, 1.0, 2.5)]
    {
        let size = size.map(|side| side * size_scale);
        let (x, y) = (4.0 * offset_scale, 8.0 * offset_scale);
        let expected = (Some(size), Some([0.0, -1.0, x, 1.0, 0.0, y]));
        assert_eq!(boxes.lookup(&path(&[1, 2, layer])), expected, "{layer}");
    }
    assert_eq!(boxes.lookup(&path(&[1, 2, 7])), (None, None));
}

#[test]
fn unusable_scales_are_ignored_and_repeated_ones_reported() {
    let mut fixture = Fixture::new(MIB);
    assert_eq!(fixture.facts.boxes.scale_of(&path(&[1])), 1.0);
    let unusable = [(5, 0.0), (3, f32::NAN), (4, -2.0), (2, f32::INFINITY)];
    for (id, factor) in [(1, 0.5)].into_iter().chain(unusable).chain([(1, 3.0)]) {
        fixture.push_scale(id, factor).unwrap();
    }
    assert!(!fixture.facts.is_empty());
    let boxes = &mut fixture.facts.boxes;
    assert_eq!(boxes.sort_and_dedup(), path(&[1]));
    assert_eq!((boxes.len(), boxes.scales().len()), (0, 5));
    assert_eq!(*boxes, boxes.clone(), "NaN equals itself");
    let usable = boxes.scales().iter().map(InstanceScale::is_usable);
    assert!(usable.eq([true, false, false, false, false]));
    assert_eq!(boxes.scale_of(&path(&[1, 2, 3, 4, 5, 6])), 0.5);
}

#[test]
fn an_empty_entry_hides_the_inner_one() {
    let mut fixture = Fixture::new(MIB);
    fixture.push_rects(&[2], &[rect(7, 0.0)]).unwrap();
    fixture.push_rects(&[1, 2], &[]).unwrap();
    let decorations = &mut fixture.facts.decorations;
    decorations.sort_and_dedup();
    assert_eq!(decorations.lookup(&path(&[1, 2])), Some(&[][..]));
    let own = decorations.lookup(&path(&[2]));
    assert_eq!(own, Some(&[rect(7, 0.0)][..]));
    assert_eq!(decorations.lookup(&path(&[3])), None);

    fixture.push_outlines(&[2], &[outline(7)]).unwrap();
    fixture.push_outlines(&[1, 2], &[]).unwrap();
    let strokes = &mut fixture.facts.derived_strokes;
    strokes.sort_and_dedup();
    assert_eq!(strokes.lookup(&path(&[1, 2])), Some(&[][..]));
    assert_eq!(strokes.lookup(&path(&[2])), Some(&[outline(7)][..]));
}

#[test]
fn remapped_duplicates_keep_the_first_and_report_the_owner() {
    let mut fixture = Fixture::new(MIB);
    for (ids, value) in [(&[5, 30][..], 1.0), (&[4], 2.0), (&[5, 20], 3.0)] {
        fixture.push_box(ids, Some([value, value]), None).unwrap();
        fixture.push_rects(ids, &[rect(1, value)]).unwrap();
        fixture
            .push_outlines(ids, &[outline(value as u32)])
            .unwrap();
    }
    let to_real = |path: &mut [WireGuid]| {
        if let [_, layer] = path {
            *layer = WireGuid::new(1, 9);
        }
    };
    let RenderFacts {
        boxes,
        decorations,
        derived_strokes,
        ..
    } = &mut fixture.facts;
    boxes.remap_paths(to_real);
    decorations.remap_paths(to_real);
    derived_strokes.remap_paths(to_real);
    assert_eq!(derived_strokes.sort_and_dedup(), path(&[5]));
    assert_eq!(derived_strokes.len(), 2);
    let kept = derived_strokes.get(&path(&[5, 9])).unwrap();
    assert_eq!(derived_strokes.outlines(kept), [outline(1)]);
    assert_eq!(boxes.sort_and_dedup(), path(&[5]));
    assert_eq!(decorations.sort_and_dedup(), path(&[5]));
    assert_eq!((boxes.len(), decorations.len()), (2, 2));
    let kept = boxes.get(&path(&[5, 9])).unwrap();
    assert_eq!(kept.size, Some([1.0, 1.0]));
    let kept = decorations.get(&path(&[5, 9])).unwrap();
    assert_eq!(decorations.rects(kept), [rect(1, 1.0)]);
    assert!(boxes.get(&path(&[4])).is_some());
}

#[test]
fn a_stroke_run_keeps_its_outlines_when_remapping_reorders_the_entries() {
    let mut fixture = Fixture::new(MIB);
    let (first, second) = ([7, 4, 9].map(outline), [2, 3].map(outline));
    fixture.push_outlines(&[5, 10], &first).unwrap();
    fixture.push_outlines(&[5, 20], &second).unwrap();
    let strokes = &mut fixture.facts.derived_strokes;
    strokes.remap_paths(|path| path[1].local_id = 50 - path[1].local_id);
    assert!(strokes.sort_and_dedup().is_empty());
    let entries = strokes.entries();
    let runs: Vec<_> = entries.map(|(p, run)| (p, strokes.outlines(run))).collect();
    let (low, high) = (path(&[5, 30]), path(&[5, 40]));
    assert_eq!(runs, [(&low[..], &second[..]), (&high[..], &first[..])]);
    assert!(runs[1].1[0].even_odd && !runs[1].1[1].even_odd);
}

#[test]
fn an_empty_path_and_an_index_past_u32_are_errors() {
    let mut fixture = Fixture::new(MIB);
    for result in [
        fixture.push_box(&[], None, None),
        fixture.push_rects(&[], &[]),
        fixture.push_outlines(&[], &[]),
    ] {
        assert!(matches!(result, Err(DesignError::Internal(_))));
    }
    assert!(fixture.facts.is_empty());
    let max = u32::MAX as usize;
    assert_eq!(next_range(max - 1, 1).unwrap(), u32::MAX - 1..u32::MAX);
    for (start, len) in [(max, 1), (usize::MAX, 1)] {
        let result = next_range(start, len);
        assert!(matches!(result, Err(DesignError::Codec(_))));
    }
}

#[test]
fn a_full_budget_leaves_the_tables_unchanged() {
    type Push = fn(&mut Fixture, u32) -> DesignResult<()>;
    let pushes: [Push; 4] = [
        |fixture, id| fixture.push_scale(id, 2.0),
        |fixture, id| fixture.push_box(&[1, id], Some([1.0, 2.0]), None),
        |fixture, id| fixture.push_rects(&[1, id], &[rect(id, 0.0); 3]),
        |fixture, id| fixture.push_outlines(&[1, id], &[outline(id); 3]),
    ];
    for push in pushes {
        let mut fixture = Fixture::new(1_000);
        let mut pushed = 0;
        let error = loop {
            let before = fixture.facts.clone();
            match push(&mut fixture, pushed) {
                Ok(()) => pushed += 1,
                Err(error) => {
                    assert_eq!(fixture.facts, before);
                    break error;
                }
            }
            assert!(pushed < 1_000);
            assert!(fixture.reservation.bytes() >= fixture.facts.heap_bytes());
        };
        assert!(matches!(error, DesignError::LimitExceeded { .. }));
        assert!(pushed > 0);
        assert!(fixture.reservation.bytes() >= fixture.facts.heap_bytes());
        assert!(fixture.budget.peak_bytes() <= 1_000);
    }
}

#[test]
fn floats_compare_by_their_bits() {
    let stored = |x: f32| StoredBox {
        path: 0..1,
        size: Some([x, 0.0]),
        transform: None,
    };
    assert_eq!(stored(f32::NAN), stored(f32::NAN));
    assert_ne!(stored(0.0), stored(-0.0));
    assert_eq!(rect(1, f32::NAN), rect(1, f32::NAN));
    assert_ne!(rect(1, 0.0), rect(1, -0.0));
    assert_ne!(rect(1, 0.0), rect(2, 0.0));
}

#[test]
fn attached_facts_are_charged_and_survive_dropping_records() {
    let mut fixture = Fixture::new(MIB);
    for id in 0..5 {
        fixture.push_box(&[id], Some([1.0, 2.0]), None).unwrap();
    }
    let expected = fixture.facts.clone();
    let Fixture {
        budget,
        reservation: charge,
        facts,
    } = fixture;
    let mut retained = message(&budget);
    let plain = retained.message.clone();
    assert!(plain.render_facts().is_empty());
    drop(plain);
    let text = format!("{:?}", retained.message);
    let before = (
        retained.message.retained_bytes(),
        retained.reservation.bytes(),
    );

    let RetainedMessage {
        message,
        reservation,
        ..
    } = &mut retained;
    message
        .attach_render_facts(facts, charge, reservation)
        .unwrap();
    assert_eq!(message.render_facts(), &expected);
    assert_eq!(format!("{message:?}"), text);
    let facts_bytes = message.render_facts().heap_bytes();
    assert!(facts_bytes > 0);
    assert_eq!(message.retained_bytes(), before.0 + facts_bytes);
    assert_eq!(reservation.bytes(), before.1 + facts_bytes);
    assert_eq!(budget.current_bytes(), reservation.bytes());

    let slices = reservation.bytes() - message.retained_bytes();
    message.retain_records(&[], reservation).unwrap();
    assert_eq!(message.render_facts(), &expected);
    assert_eq!(message.retained_bytes(), facts_bytes);
    assert_eq!(reservation.bytes(), facts_bytes + slices);
    assert_eq!(budget.current_bytes(), reservation.bytes());
    drop(retained);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn messages_with_different_facts_differ() {
    let mut fixture = Fixture::new(MIB);
    fixture.push_rects(&[1], &[]).unwrap();
    let (plain, mut other) = (message(&fixture.budget), message(&fixture.budget));
    assert_eq!(plain.message, other.message);
    other
        .message
        .attach_render_facts(fixture.facts, fixture.reservation, &mut other.reservation)
        .unwrap();
    assert_ne!(plain.message, other.message);
}

#[test]
fn a_refused_attach_changes_nothing() {
    let budget = RequestMemoryBudget::new(MIB);
    let facts = || {
        let mut charge = budget.try_reserve(0).unwrap();
        let mut facts = RenderFacts::default();
        let boxes = &mut facts.boxes;
        boxes
            .push(&path(&[1]), None, Some(MOVE), &budget, &mut charge)
            .unwrap();
        (facts, charge)
    };
    let RetainedMessage {
        mut message,
        mut reservation,
        ..
    } = message(&budget);
    let held = reservation.bytes();

    let clone = message.clone();
    let (shared, charge) = facts();
    let result = message.attach_render_facts(shared, charge, &mut reservation);
    assert!(matches!(result, Err(DesignError::Internal(_))));
    drop(clone);
    let (uncharged, _) = facts();
    let nothing = budget.try_reserve(0).unwrap();
    let result = message.attach_render_facts(uncharged, nothing, &mut reservation);
    assert!(matches!(result, Err(DesignError::Internal(_))));
    assert!(message.render_facts().is_empty());
    assert_eq!((reservation.bytes(), budget.current_bytes()), (held, held));

    let (first, charge) = facts();
    message
        .attach_render_facts(first, charge, &mut reservation)
        .unwrap();
    let held = reservation.bytes();
    let (second, charge) = facts();
    let result = message.attach_render_facts(second, charge, &mut reservation);
    assert!(matches!(result, Err(DesignError::Internal(_))));
    assert_eq!((reservation.bytes(), budget.current_bytes()), (held, held));
}
