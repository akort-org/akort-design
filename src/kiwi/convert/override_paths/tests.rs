use super::*;
use crate::ir::{DecorationRect, DerivedTextGlyph, Transform2D};
use crate::kiwi::convert::utf::{guid_to_kiwi, matrix_to_kiwi, vector_to_kiwi};

type Fields = Vec<(&'static str, KiwiValue)>;

const OUTSIDE: &str = "OverridePathOutsideComponent";

fn g(local: u32) -> WireGuid {
    WireGuid::new(1, local)
}

fn gs(locals: &[u32]) -> Vec<WireGuid> {
    locals.iter().copied().map(g).collect()
}

fn obj(fields: Fields) -> KiwiValue {
    let owned = fields.into_iter().map(|(k, v)| (k.to_owned(), v));
    KiwiValue::Object(owned.collect())
}

fn key(local: u32) -> Fields {
    vec![("overrideKey", guid_to_kiwi(g(local)))]
}

fn symbol_data(symbol: u32, swaps: &[(&[u32], u32)]) -> (&'static str, KiwiValue) {
    let rows = swaps.iter().map(|(path, to)| {
        let guids = gs(path).into_iter().map(guid_to_kiwi).collect();
        obj(vec![
            ("guidPath", obj(vec![("guids", KiwiValue::Array(guids))])),
            ("overriddenSymbolID", guid_to_kiwi(g(*to))),
        ])
    });
    let rows = KiwiValue::Array(rows.collect());
    let data = vec![
        ("symbolID", guid_to_kiwi(g(symbol))),
        ("symbolOverrides", rows),
    ];
    ("symbolData", obj(data))
}

#[derive(Default)]
struct Fixture {
    index: OverridePathIndex,
    ids: BTreeMap<WireGuid, NodeId>,
    budget: RequestMemoryBudget,
}

impl Fixture {
    fn add(&mut self, local: u32, parent: u32, kind: &str, extra: Fields) -> KiwiValue {
        let mut fields = vec![
            ("guid", guid_to_kiwi(g(local))),
            ("type", KiwiValue::enum_named(kind)),
        ];
        fields.extend(extra);
        let nc = obj(fields);
        self.index
            .record_node(&nc, g(local), Some(g(parent)), &self.budget)
            .expect("record");
        self.ids.insert(g(local), NodeId::new(format!("n{local}")));
        nc
    }

    fn instance(&mut self, local: u32, parent: u32, data: (&'static str, KiwiValue)) -> Scoped {
        let nc = self.add(local, parent, "INSTANCE", vec![data]);
        Scoped(self.index.instance_scope(&nc, &self.ids))
    }

    fn resolve(&self, scope: &Scoped, path: &[u32]) -> Vec<WireGuid> {
        self.index.resolve_guids(&scope.0, &gs(path), &self.ids)
    }

    fn finish(&self, preserved: &mut PreservedFigData) -> ImportDiagnostics {
        self.finish_with(preserved, &mut RenderFacts::default())
    }

    fn finish_with(
        &self,
        preserved: &mut PreservedFigData,
        facts: &mut RenderFacts,
    ) -> ImportDiagnostics {
        let mut res = self.budget.try_reserve(100_000).expect("reservation");
        self.index
            .finish(preserved, facts, &self.ids, &self.budget, &mut res)
            .expect("finish")
    }
}

struct Scoped(InstanceOverrideScope);

fn count(diagnostics: &ImportDiagnostics, code: &str) -> u64 {
    diagnostics.entries().get(code).map_or(0, |e| e.count)
}

fn glyph_text(blob: u32) -> DerivedSymbolText {
    DerivedSymbolText {
        glyphs: vec![DerivedTextGlyph {
            commands_blob: blob,
            ..DerivedTextGlyph::default()
        }],
        transform_offset: Some([3.0, 4.0]),
        ..DerivedSymbolText::default()
    }
}

#[test]
fn shared_key_resolves_in_the_master_of_each_instance() {
    let mut f = Fixture::default();
    // Instances are recorded before their masters, as scan order allows.
    let first = f.instance(50, 1, symbol_data(10, &[]));
    let second = f.instance(51, 1, symbol_data(20, &[]));
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(11, 10, "FRAME", vec![]);
    f.add(12, 11, "TEXT", key(900));
    f.add(20, 1, "SYMBOL", vec![]);
    f.add(21, 20, "TEXT", key(900));

    assert_eq!(f.resolve(&first, &[900]), gs(&[12]));
    assert_eq!(f.resolve(&second, &[900]), gs(&[21]));
    let ids = f.index.resolve_path(&second.0, &gs(&[900]), &f.ids);
    assert_eq!(ids, [NodeId::new("n21")]);
}

#[test]
fn node_guid_beats_an_equal_override_key() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(11, 10, "TEXT", key(12));
    f.add(12, 10, "TEXT", vec![]);
    let scope = f.instance(50, 1, symbol_data(10, &[]));
    assert_eq!(f.resolve(&scope, &[12]), gs(&[12]));
}

#[test]
fn master_root_keeps_the_current_master() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", key(910));
    f.add(11, 10, "TEXT", key(900));
    let scope = f.instance(50, 1, symbol_data(10, &[]));
    assert_eq!(f.resolve(&scope, &[10, 900]), gs(&[10, 11]));
    assert_eq!(f.resolve(&scope, &[910, 900]), gs(&[10, 11]));
}

/// Outer master 10 holds nested instance 11 of 20, which holds instance 21 of 30; 40 is a swap target.
fn nested(swaps_on_11: &[(&[u32], u32)]) -> Fixture {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    let mut extra = key(901);
    extra.push(symbol_data(20, swaps_on_11));
    f.add(11, 10, "INSTANCE", extra);
    f.add(20, 1, "SYMBOL", vec![]);
    let mut extra = key(902);
    extra.push(symbol_data(30, &[]));
    f.add(21, 20, "INSTANCE", extra);
    for (root, leaf) in [(30, 31), (40, 41), (45, 46)] {
        f.add(root, 1, "SYMBOL", vec![]);
        f.add(leaf, root, "TEXT", key(900));
    }
    f
}

#[test]
fn nested_instances_enter_their_own_master() {
    let mut f = nested(&[]);
    let scope = f.instance(50, 1, symbol_data(10, &[]));
    assert_eq!(f.resolve(&scope, &[901, 902, 900]), gs(&[11, 21, 31]));
    assert_eq!(f.resolve(&scope, &[11, 902, 900]), gs(&[11, 21, 31]));
    // The inner key is not visible from the outer master.
    assert_eq!(f.resolve(&scope, &[900]), gs(&[900]));
}

#[test]
fn swapped_nested_instance_resolves_in_the_swapped_master() {
    let mut f = nested(&[]);
    let by_key = f.instance(50, 1, symbol_data(10, &[(&[901, 902], 40)]));
    assert_eq!(f.resolve(&by_key, &[901, 902, 900]), gs(&[11, 21, 41]));
    assert_eq!(f.resolve(&by_key, &[11, 21, 900]), gs(&[11, 21, 41]));

    let mut f = nested(&[(&[902], 40)]);
    let plain = f.instance(50, 1, symbol_data(10, &[]));
    assert_eq!(f.resolve(&plain, &[901, 902, 900]), gs(&[11, 21, 41]));
    let outer = f.instance(51, 1, symbol_data(10, &[(&[11, 21], 45)]));
    assert_eq!(f.resolve(&outer, &[901, 902, 900]), gs(&[11, 21, 46]));
}

#[test]
fn swap_row_may_depend_on_a_shorter_swap_row() {
    let mut f = nested(&[]);
    f.add(60, 1, "SYMBOL", vec![]);
    let mut extra = key(903);
    extra.push(symbol_data(30, &[]));
    f.add(61, 60, "INSTANCE", extra);
    let swaps: [(&[u32], u32); 2] = [(&[901, 903], 40), (&[901], 60)];
    let scope = f.instance(50, 1, symbol_data(10, &swaps));
    assert_eq!(f.resolve(&scope, &[901, 903, 900]), gs(&[11, 61, 41]));
}

#[test]
fn segment_outside_the_master_falls_back_to_the_document_and_is_reported() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(70, 1, "FRAME", vec![]);
    let scope = f.instance(50, 1, symbol_data(10, &[]));
    let ids = f.index.resolve_path(&scope.0, &gs(&[70]), &f.ids);
    assert_eq!(ids, [NodeId::new("n70")]);
    let out = f.finish(&mut PreservedFigData::default());
    assert_eq!(count(&out, OUTSIDE), 1);
    assert_eq!(count(&out, "UnresolvedOverridePath"), 0);
    assert_eq!(out.entries()[OUTSIDE].sample_node_ids, ["n50"]);
}

#[test]
fn only_layers_known_to_be_elsewhere_are_reported_as_outside() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.instance(11, 10, symbol_data(20, &[]));
    f.add(12, 11, "FRAME", vec![]);
    f.add(20, 1, "SYMBOL", vec![]);
    f.add(70, 1, "FRAME", vec![]);
    // A GUID that has a node id but no record of its own, like a layer of a hidden duplicate.
    f.ids.insert(g(80), NodeId::new("n80"));
    let slotted = f.instance(50, 1, symbol_data(10, &[]));
    let absent = f.instance(51, 1, symbol_data(99, &[]));
    for (scope, path) in [
        (&slotted, &[11, 12][..]),
        (&slotted, &[80]),
        (&absent, &[70]),
    ] {
        f.index.resolve_path(&scope.0, &gs(path), &f.ids);
    }
    assert!(f.finish(&mut PreservedFigData::default()).is_empty());
}

fn assign(def: u32, to: u32) -> KiwiValue {
    let value = obj(vec![("guidValue", guid_to_kiwi(g(to)))]);
    obj(vec![("defID", guid_to_kiwi(g(def))), ("value", value)])
}

fn assigned(swaps: &[(u32, u32)]) -> (&'static str, KiwiValue) {
    let list = swaps.iter().map(|&(def, to)| assign(def, to)).collect();
    ("componentPropAssignments", KiwiValue::Array(list))
}

fn path_row(path: &[u32], field: (&'static str, KiwiValue)) -> KiwiValue {
    let guids = gs(path).into_iter().map(guid_to_kiwi).collect();
    let path = obj(vec![("guids", KiwiValue::Array(guids))]);
    obj(vec![("guidPath", path), field])
}

fn data_with_rows(symbol: u32, rows: Vec<KiwiValue>) -> (&'static str, KiwiValue) {
    let data = vec![
        ("symbolID", guid_to_kiwi(g(symbol))),
        ("symbolOverrides", KiwiValue::Array(rows)),
    ];
    ("symbolData", obj(data))
}

fn prop_def(def: u32, parent: Option<u32>) -> (&'static str, KiwiValue) {
    let mut fields = vec![("id", guid_to_kiwi(g(def)))];
    fields.extend(parent.map(|parent| ("parentPropDefId", guid_to_kiwi(g(parent)))));
    ("componentPropDefs", KiwiValue::Array(vec![obj(fields)]))
}

/// Set 5 holds variants 10 and 15, with icons 11 and 16 (key 901) of 30, swapped by properties 501 and
/// 502 of set property 500. Component 60 holds instance 61 (key 902) of variant 10.
fn swap_props() -> Fixture {
    let mut f = Fixture::default();
    f.add(5, 1, "FRAME", vec![prop_def(500, None)]);
    for (variant, icon, def) in [(10, 11, 501), (15, 16, 502)] {
        f.add(variant, 5, "SYMBOL", vec![prop_def(def, Some(500))]);
        let link = obj(vec![
            ("nodeField", KiwiValue::Uint(2)),
            ("defID", guid_to_kiwi(g(def))),
        ]);
        let mut extra = key(901);
        extra.push(symbol_data(30, &[]));
        extra.push(("componentPropRefs", KiwiValue::Array(vec![link])));
        f.add(icon, variant, "INSTANCE", extra);
    }
    for (root, leaf) in [(30, 31), (40, 41), (45, 46)] {
        f.add(root, 1, "SYMBOL", vec![]);
        f.add(leaf, root, "TEXT", key(900));
    }
    f.add(60, 1, "SYMBOL", vec![]);
    let mut extra = key(902);
    extra.push(symbol_data(10, &[]));
    f.add(61, 60, "INSTANCE", extra);
    f
}

fn scoped(f: &mut Fixture, local: u32, extra: Fields) -> Scoped {
    let nc = f.add(local, 1, "INSTANCE", extra);
    Scoped(f.index.instance_scope(&nc, &f.ids))
}

#[test]
fn path_resolves_in_the_component_chosen_by_a_swap_property() {
    let mut f = swap_props();
    let default = scoped(&mut f, 50, vec![symbol_data(10, &[])]);
    assert_eq!(f.resolve(&default, &[901, 900]), gs(&[11, 31]));
    // The definition of the set and that of the variant name the same property.
    for (local, def) in [(51, 500), (52, 501)] {
        let extra = vec![symbol_data(10, &[]), assigned(&[(def, 40)])];
        let own = scoped(&mut f, local, extra);
        assert_eq!(f.resolve(&own, &[901, 900]), gs(&[11, 41]));
    }
    let empty_path = data_with_rows(10, vec![path_row(&[], assigned(&[(500, 45)]))]);
    let extra = vec![empty_path, assigned(&[(500, 40)])];
    let on_empty_row = scoped(&mut f, 53, extra);
    assert_eq!(f.resolve(&on_empty_row, &[901, 900]), gs(&[11, 46]));
}

#[test]
fn stored_facts_follow_a_swap_property() {
    let mut f = swap_props();
    let extra = vec![symbol_data(10, &[]), assigned(&[(500, 40)])];
    scoped(&mut f, 50, extra);
    let mut facts = stored_facts(&f, &[&[50, 901, 900]]);
    let out = f.finish_with(&mut PreservedFigData::default(), &mut facts);
    assert!(out.is_empty());
    assert!(facts.boxes.get(&gs(&[50, 11, 41])).is_some());
}

#[test]
fn swap_property_assigned_on_a_nested_instance_is_followed() {
    let mut f = swap_props();
    let row = path_row(&[902], assigned(&[(501, 40)]));
    let outer = scoped(&mut f, 50, vec![data_with_rows(60, vec![row])]);
    assert_eq!(f.resolve(&outer, &[902, 901, 900]), gs(&[61, 11, 41]));
    // An assignment on the outer instance does not reach the layers of the nested one.
    let extra = vec![symbol_data(60, &[]), assigned(&[(500, 40)])];
    let too_far = scoped(&mut f, 51, extra);
    assert_eq!(f.resolve(&too_far, &[902, 901, 900]), gs(&[61, 11, 31]));
}

#[test]
fn the_later_of_a_swap_row_and_a_swap_property_wins() {
    let mut f = swap_props();
    let by_prop = || path_row(&[902], assigned(&[(500, 40)]));
    let by_row = || path_row(&[902, 901], ("overriddenSymbolID", guid_to_kiwi(g(45))));
    for (local, rows, leaf) in [
        (50, vec![by_prop(), by_row()], 46),
        (51, vec![by_row(), by_prop()], 41),
    ] {
        let scope = scoped(&mut f, local, vec![data_with_rows(60, rows)]);
        assert_eq!(f.resolve(&scope, &[902, 901, 900]), gs(&[61, 11, leaf]));
    }
}

#[test]
fn swap_property_of_a_sibling_variant_or_to_an_absent_component_is_ignored() {
    let mut f = swap_props();
    for (local, swap) in [(50, (502, 40)), (51, (500, 99))] {
        let extra = vec![symbol_data(10, &[]), assigned(&[swap])];
        let scope = scoped(&mut f, local, extra);
        assert_eq!(f.resolve(&scope, &[901, 900]), gs(&[11, 31]));
    }
}

#[test]
fn definitions_of_every_variant_selected_for_an_instance_count() {
    let mut f = swap_props();
    // The outer instance turns 61 from variant 10 into 15.
    let to_15 = path_row(&[902], ("overriddenSymbolID", guid_to_kiwi(g(15))));
    let outer = scoped(&mut f, 50, vec![data_with_rows(60, vec![to_15])]);
    let symbols = f.index.instance_symbols(&outer.0, &gs(&[902]), &f.ids);
    assert_eq!(symbols, gs(&[15, 10]));
    let stale = |def, symbols: &[u32]| f.index.is_sibling_variant_def(g(def), &gs(symbols));
    assert!(!stale(501, &[15, 10]) && !stale(502, &[15, 10]));
    assert!(stale(501, &[15]) && stale(502, &[10]));
    // The set's own property, an unknown one, and an instance of another component.
    assert!(!stale(500, &[10]) && !stale(999, &[10]) && !stale(501, &[30]));
}

#[test]
fn definition_shared_by_variants_counts_for_each_owner() {
    let mut f = swap_props();
    f.add(6, 1, "FRAME", vec![prop_def(600, None)]);
    // Variants 20 and 25 declare one GUID, the sibling last; variant 27 does not declare it.
    f.add(20, 6, "SYMBOL", vec![prop_def(601, Some(600))]);
    let link = obj(vec![
        ("nodeField", KiwiValue::Uint(2)),
        ("defID", guid_to_kiwi(g(601))),
    ]);
    let mut icon = key(901);
    icon.push(symbol_data(30, &[]));
    icon.push(("componentPropRefs", KiwiValue::Array(vec![link])));
    f.add(21, 20, "INSTANCE", icon);
    f.add(25, 6, "SYMBOL", vec![prop_def(601, Some(600))]);
    f.add(27, 6, "SYMBOL", vec![]);

    let extra = vec![symbol_data(20, &[]), assigned(&[(601, 40)])];
    let scope = scoped(&mut f, 50, extra);
    assert_eq!(f.resolve(&scope, &[901, 900]), gs(&[21, 41]));

    let stale = |f: &Fixture, symbol| f.index.is_sibling_variant_def(g(601), &gs(&[symbol]));
    assert!(!stale(&f, 20) && !stale(&f, 25) && stale(&f, 27));
    // Another set that declares the parent GUID later does not hide the sibling.
    f.add(7, 1, "FRAME", vec![prop_def(600, None)]);
    assert!(!stale(&f, 20) && !stale(&f, 25) && stale(&f, 27));
}

#[test]
fn only_resolve_path_counts_unresolved_segments() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    let scope = f.instance(50, 1, symbol_data(10, &[]));
    assert_eq!(f.resolve(&scope, &[800]), gs(&[800]));
    for path in [&[800_u32][..], &[801, 802]] {
        let ids = f.index.resolve_path(&scope.0, &gs(path), &f.ids);
        assert_eq!(ids[0], NodeId::new(g(path[0]).to_string()));
    }
    let mut preserved = PreservedFigData::default();
    let texts = &mut preserved.derived_symbol_text;
    texts.insert("1:50/1:803".to_owned(), glyph_text(1));

    let out = f.finish(&mut preserved);
    assert_eq!(count(&out, "UnresolvedOverridePath"), 4);
    let samples = &out.entries()["UnresolvedOverridePath"].sample_node_ids;
    assert_eq!(samples, &["n50"]);
    assert!(preserved.derived_symbol_text.contains_key("1:50/1:803"));
}

#[test]
fn repeated_key_in_one_master_uses_the_lowest_guid_and_is_reported() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(12, 10, "TEXT", key(900));
    f.add(11, 10, "TEXT", key(900));
    let scope = f.instance(50, 1, symbol_data(10, &[]));
    let ids = f.index.resolve_path(&scope.0, &gs(&[900]), &f.ids);
    assert_eq!(ids, [NodeId::new("n11")]);
    let out = f.finish(&mut PreservedFigData::default());
    assert_eq!(count(&out, "AmbiguousOverrideKey"), 1);
}

#[test]
fn derived_text_moves_to_the_real_node_path() {
    let mut f = nested(&[]);
    f.instance(50, 1, symbol_data(10, &[(&[901, 902], 40)]));
    let mut preserved = PreservedFigData::default();
    let texts = &mut preserved.derived_symbol_text;
    texts.insert("1:50/1:901/1:902/1:900".to_owned(), glyph_text(7));

    let mut res = f.budget.try_reserve(10_000).expect("reservation");
    let out = f
        .index
        .finish(
            &mut preserved,
            &mut RenderFacts::default(),
            &f.ids,
            &f.budget,
            &mut res,
        )
        .expect("finish");
    assert!(out.is_empty());
    let texts = &preserved.derived_symbol_text;
    assert_eq!(texts.len(), 1);
    assert_eq!(texts["1:50/1:11/1:21/1:41"], glyph_text(7));
}

#[test]
fn derived_text_never_overwrites_an_existing_path() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(11, 10, "TEXT", key(900));
    f.instance(50, 1, symbol_data(10, &[]));
    let mut preserved = PreservedFigData::default();
    let texts = &mut preserved.derived_symbol_text;
    texts.insert("1:50/1:11".to_owned(), glyph_text(1));
    texts.insert("1:50/1:900".to_owned(), glyph_text(2));

    let out = f.finish(&mut preserved);
    assert_eq!(count(&out, "DuplicateDerivedTextPath"), 1);
    let texts = &preserved.derived_symbol_text;
    assert_eq!(texts.len(), 1);
    assert_eq!(texts["1:50/1:11"], glyph_text(1));
}

/// A stored box and a decoration at each path; the size is the position in `paths`.
fn stored_facts(f: &Fixture, paths: &[&[u32]]) -> RenderFacts {
    let mut facts = RenderFacts::default();
    let mut res = f.budget.try_reserve(0).expect("reservation");
    for (i, path) in paths.iter().enumerate() {
        let (path, v) = (gs(path), i as f32);
        let rect = DecorationRect {
            style_id: i as u32,
            rect: [v; 4],
        };
        let boxes = &mut facts.boxes;
        boxes
            .push(&path, Some([v; 2]), None, &f.budget, &mut res)
            .expect("box");
        let decorations = &mut facts.decorations;
        decorations
            .push(&path, &[rect], &f.budget, &mut res)
            .expect("decoration");
    }
    facts
}

#[test]
fn stored_facts_move_to_the_real_node_path() {
    let mut f = nested(&[]);
    f.instance(50, 1, symbol_data(10, &[(&[901, 902], 40)]));
    // The one-GUID path is the node's own record, although 900 is also an override key.
    let mut facts = stored_facts(&f, &[&[50, 901, 902, 900], &[900]]);

    let out = f.finish_with(&mut PreservedFigData::default(), &mut facts);
    assert!(out.is_empty());
    for (path, index) in [(&[50, 11, 21, 41][..], 0_u32), (&[900], 1)] {
        let stored = facts.boxes.get(&gs(path)).expect("box");
        assert_eq!(stored.size, Some([index as f32; 2]));
        let rects = facts.decorations.lookup(&gs(path)).expect("decoration");
        assert_eq!(rects[0].style_id, index);
    }
    assert!(facts.boxes.get(&gs(&[50, 901, 902, 900])).is_none());
}

#[test]
fn stored_facts_of_one_layer_keep_the_first_and_are_reported() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(11, 10, "TEXT", key(900));
    f.instance(50, 1, symbol_data(10, &[]));
    let mut facts = stored_facts(&f, &[&[50, 900], &[50, 11]]);

    let out = f.finish_with(&mut PreservedFigData::default(), &mut facts);
    assert_eq!((facts.boxes.len(), facts.decorations.len()), (1, 1));
    let kept = facts.boxes.get(&gs(&[50, 11])).expect("box");
    assert_eq!(kept.size, Some([0.0; 2]));
    assert_eq!(count(&out, "DuplicateStoredGeometryPath"), 2);
    let samples = &out.entries()["DuplicateStoredGeometryPath"].sample_node_ids;
    assert_eq!(samples, &["n50"]);
}

#[test]
fn a_layer_with_text_box_and_decorations_is_counted_once() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.add(11, 10, "TEXT", key(900));
    f.add(12, 10, "TEXT", key(900));
    f.instance(50, 1, symbol_data(10, &[]));
    // 802 has only a text, 803 no text; 900 is ambiguous.
    let mut facts = stored_facts(&f, &[&[50, 800], &[50, 803], &[50, 900]]);
    let mut preserved = PreservedFigData::default();
    let texts = &mut preserved.derived_symbol_text;
    for path in ["1:50/1:800", "1:50/1:802", "1:50/1:900"] {
        texts.insert(path.to_owned(), glyph_text(1));
    }

    let out = f.finish_with(&mut preserved, &mut facts);
    assert_eq!(count(&out, "UnresolvedOverridePath"), 3);
    assert_eq!(count(&out, "AmbiguousOverrideKey"), 1);
    assert!(preserved.derived_symbol_text.contains_key("1:50/1:11"));
    assert!(facts.boxes.get(&gs(&[50, 11])).is_some());
    assert!(facts.decorations.get(&gs(&[50, 11])).is_some());
}

#[test]
fn an_unset_guid_in_a_stored_path_is_unresolved() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    let unset = WireGuid::new(u32::MAX, u32::MAX);
    f.add(11, 10, "FRAME", vec![("overrideKey", guid_to_kiwi(unset))]);
    f.instance(50, 1, symbol_data(10, &[]));
    let mut facts = RenderFacts::default();
    let mut res = f.budget.try_reserve(0).expect("reservation");
    let size = Some([1.0; 2]);
    let boxes = &mut facts.boxes;
    boxes
        .push(&[g(50), unset], size, None, &f.budget, &mut res)
        .expect("box");

    let out = f.finish_with(&mut PreservedFigData::default(), &mut facts);
    assert_eq!(count(&out, "UnresolvedOverridePath"), 1);
    assert!(facts.boxes.get(&gs(&[50, 11])).is_none());
}

#[test]
fn only_stored_boxes_count_unresolved_segments() {
    let mut f = Fixture::default();
    f.add(10, 1, "SYMBOL", vec![]);
    f.instance(50, 1, symbol_data(10, &[]));
    let mut facts = stored_facts(&f, &[&[50, 800]]);

    let out = f.finish_with(&mut PreservedFigData::default(), &mut facts);
    assert_eq!(count(&out, "UnresolvedOverridePath"), 1);
    assert!(facts.boxes.get(&gs(&[50, 800])).is_some());
}

#[test]
fn cyclic_parents_and_masters_terminate() {
    let mut f = Fixture::default();
    f.add(10, 11, "FRAME", vec![]);
    f.add(11, 10, "FRAME", key(900));
    f.add(20, 1, "SYMBOL", vec![]);
    let mut extra = key(901);
    extra.push(symbol_data(20, &[(&[901, 901], 20)]));
    f.add(21, 20, "INSTANCE", extra);
    let in_cycle = f.instance(50, 1, symbol_data(12, &[]));
    assert_eq!(f.resolve(&in_cycle, &[900]), gs(&[900]));
    let recursive = f.instance(51, 1, symbol_data(20, &[]));
    let resolved = f.resolve(&recursive, &[901; 200]);
    assert_eq!(resolved[..60], gs(&[21; 60]));
    assert_eq!(resolved.len(), 200);
}

#[test]
fn wire_path_and_stack_modes_read_recorded_facts() {
    let mut f = Fixture::default();
    let mode = |m: &str| ("stackMode", KiwiValue::enum_named(m));
    f.add(10, 1, "SYMBOL", vec![mode("HORIZONTAL")]);
    let mut extra = key(900);
    extra.push(mode("NONE"));
    f.add(11, 10, "FRAME", extra);
    let unset = WireGuid::new(u32::MAX, u32::MAX);
    f.add(12, 10, "FRAME", vec![("overrideKey", guid_to_kiwi(unset))]);

    assert_eq!(f.index.wire_path(&gs(&[11, 12, 99])), gs(&[900, 12, 99]));
    let modes = f.index.stack_modes(g(11));
    assert_eq!(modes, (Some("NONE"), Some("HORIZONTAL")));
    assert_eq!(f.index.stack_modes(g(10)), (Some("HORIZONTAL"), None));
    assert_eq!(f.index.stack_modes(g(99)), (None, None));
}

#[test]
fn instance_parent_reports_no_stack_mode_but_keeps_its_own() {
    let mut f = Fixture::default();
    let mode = |m: &str| ("stackMode", KiwiValue::enum_named(m));
    f.add(50, 1, "INSTANCE", vec![mode("VERTICAL")]);
    f.add(51, 50, "FRAME", vec![mode("GRID")]);
    assert_eq!(f.index.stack_modes(g(51)), (Some("GRID"), None));
    assert_eq!(f.index.stack_modes(g(50)), (Some("VERTICAL"), None));
}

#[test]
fn non_finite_sizes_are_reported_once_per_field() {
    let mut f = Fixture::default();
    f.add(10, 1, "FRAME", vec![("size", vector_to_kiwi(5.0, 6.0))]);
    let broken = Transform2D {
        m02: f32::NAN,
        ..Transform2D::identity()
    };
    let extra = vec![
        ("size", vector_to_kiwi(f32::NAN, f32::INFINITY)),
        ("borderTopWeight", KiwiValue::Float(f32::NAN)),
        ("transform", matrix_to_kiwi(broken)),
    ];
    f.add(11, 1, "FRAME", extra);
    let out = f.finish(&mut PreservedFigData::default());
    assert_eq!(count(&out, "NonFiniteSizeSanitized"), 3);
    let samples = &out.entries()["NonFiniteSizeSanitized"].sample_node_ids;
    assert_eq!(samples, &["n11"]);
}

#[test]
fn non_finite_boxes_of_sublayers_are_reported() {
    let mut f = Fixture::default();
    let broken = Transform2D {
        m00: f32::NAN,
        ..Transform2D::identity()
    };
    let layout = obj(vec![("layoutSize", vector_to_kiwi(1.0, 1.0))]);
    let rows = vec![
        obj(vec![("size", vector_to_kiwi(f32::NAN, 1.0))]),
        obj(vec![
            ("size", vector_to_kiwi(2.0, 1.0)),
            ("transform", matrix_to_kiwi(broken)),
        ]),
        // The layout size is what the text uses, so only the box of the layer is broken.
        obj(vec![
            ("size", vector_to_kiwi(f32::INFINITY, 1.0)),
            ("derivedTextData", layout),
        ]),
        // Here the size stands for the text and must not be counted twice.
        obj(vec![
            ("size", vector_to_kiwi(f32::INFINITY, 1.0)),
            ("derivedTextData", obj(vec![])),
        ]),
    ];
    let extra = vec![("derivedSymbolData", KiwiValue::Array(rows))];
    f.add(50, 1, "INSTANCE", extra);
    let out = f.finish(&mut PreservedFigData::default());
    assert_eq!(count(&out, "NonFiniteSizeSanitized"), 4);
}
