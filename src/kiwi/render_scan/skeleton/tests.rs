//! Tests of the first pass, and the record fixture the closure tests share.
use super::*;
use crate::kiwi::schema_table::{KiwiValue, encode_message, try_default_fig_schema};
use fixture::{Record, alias, guid, internal_canvas, list, object, scan};

/// Records for the tests of the scan, encoded with the embedded schema; every GUID is `1:id`.
pub(crate) mod fixture {
    use super::*;
    use crate::kiwi::convert::AKORT_SEMANTIC_ID_KEY;
    use crate::kiwi::schema_table::{KiwiValue, encode_message, try_default_fig_schema};

    pub(crate) const BLOBS: u32 = 8;

    pub(crate) fn object<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(entries.map(|(key, value)| (key.to_owned(), value)).into())
    }

    pub(crate) fn guid(id: u32) -> KiwiValue {
        object([
            ("sessionID", KiwiValue::Uint(1)),
            ("localID", KiwiValue::Uint(id)),
        ])
    }

    pub(crate) fn list<const N: usize>(items: [KiwiValue; N]) -> KiwiValue {
        KiwiValue::Array(items.into())
    }

    /// A `VariableData` bound to variable `id`.
    pub(crate) fn alias(id: u32) -> KiwiValue {
        let variable = object([("guid", guid(id))]);
        object([("value", object([("alias", variable)]))])
    }

    #[derive(Clone)]
    pub(crate) struct Record(BTreeMap<String, KiwiValue>);

    impl Record {
        pub(crate) fn new(id: u32, node_type: &str) -> Self {
            Self(BTreeMap::from([
                ("guid".to_owned(), guid(id)),
                ("type".to_owned(), KiwiValue::enum_named(node_type)),
            ]))
        }

        pub(crate) fn with(mut self, field: &str, value: KiwiValue) -> Self {
            self.0.insert(field.to_owned(), value);
            self
        }

        pub(crate) fn under(self, parent: u32, position: &str) -> Self {
            let position = KiwiValue::String(position.to_owned());
            let index = object([("guid", guid(parent)), ("position", position)]);
            self.with("parentIndex", index)
        }

        pub(crate) fn named(self, semantic_id: &str) -> Self {
            let text = |value: &str| KiwiValue::String(value.to_owned());
            let entry = object([
                ("pluginID", text("akort.design")),
                ("key", text(AKORT_SEMANTIC_ID_KEY)),
                ("value", text(semantic_id)),
            ]);
            self.with("pluginData", list([entry]))
        }

        pub(crate) fn instance_of(self, master: u32) -> Self {
            self.with("symbolData", object([("symbolID", guid(master))]))
        }

        pub(crate) fn styled(self, style: u32) -> Self {
            self.with("styleIdForFill", object([("guid", guid(style))]))
        }

        pub(crate) fn drawn_with(self, blob: u32) -> Self {
            let network = object([("vectorNetworkBlob", KiwiValue::Uint(blob))]);
            self.with("vectorData", network)
        }

        pub(crate) fn removed(self) -> Self {
            self.with("phase", KiwiValue::enum_named("REMOVED"))
        }

        fn encode(self) -> Vec<u8> {
            let schema = try_default_fig_schema().unwrap();
            encode_message(schema, "NodeChange", &KiwiValue::Object(self.0)).unwrap()
        }
    }

    pub(crate) fn internal_canvas(id: u32) -> Record {
        Record::new(id, "CANVAS").with("internalOnly", KiwiValue::Bool(true))
    }

    /// A whole message with `records` and [`BLOBS`] blobs, where blob `i` holds `i + 1` bytes of value `i`.
    pub(crate) fn message(records: impl IntoIterator<Item = Record>) -> Vec<u8> {
        let blob = |i: u32| {
            let bytes = vec![i as u8; i as usize + 1];
            object([("bytes", KiwiValue::Bytes(bytes))])
        };
        let records = records
            .into_iter()
            .map(|record| KiwiValue::Object(record.0));
        let message = object([
            ("nodeChanges", KiwiValue::Array(records.collect())),
            ("blobs", KiwiValue::Array((0..BLOBS).map(blob).collect())),
        ]);
        encode_message(try_default_fig_schema().unwrap(), "Message", &message).unwrap()
    }

    /// Scans `records` and [`BLOBS`] blobs; `record_order` is the place in `records`.
    pub(crate) fn scan(
        records: impl IntoIterator<Item = Record>,
        budget: &RequestMemoryBudget,
    ) -> Skeleton {
        let mut builder = SkeletonBuilder::new(try_default_fig_schema().unwrap(), budget).unwrap();
        let mut offset = 0;
        for (order, record) in (0..).zip(records) {
            let bytes = record.encode();
            let range = WireByteRange::new(offset, u32::try_from(bytes.len()).unwrap());
            offset += range.len;
            builder.push_record(&bytes, range, order).unwrap();
        }
        for index in 0..BLOBS {
            let range = WireByteRange::new(offset + index, 1);
            builder.push_blob_range(range, index).unwrap();
        }
        builder.finish().unwrap()
    }
}

fn span(refs_end: u32, blob_refs_end: u32, position_end: u32) -> NodeSpan {
    NodeSpan {
        refs_end,
        blob_refs_end,
        position_end,
    }
}

fn ids(skeleton: &Skeleton) -> Vec<(u32, &str)> {
    let ids = skeleton.semantic_ids.iter();
    ids.map(|(guid, id)| (guid.local_id, id.as_str())).collect()
}

fn refs(skeleton: &Skeleton, record: u32) -> Vec<u32> {
    let refs = skeleton.refs_of(record).iter();
    refs.map(|guid| guid.local_id).collect()
}

#[test]
fn a_guid_counts_only_while_its_last_record_is_live() {
    let budget = RequestMemoryBudget::default();
    let frame = |id| Record::new(id, "FRAME");
    let records = [frame(8), frame(9).removed(), frame(8).removed(), frame(9)];
    let skeleton = scan(records, &budget);
    assert_eq!(skeleton.live_record(WireGuid::new(1, 8)), None);
    assert_eq!(skeleton.live_record(WireGuid::new(1, 9)), Some(3));
    let removed: Vec<_> = skeleton.nodes.iter().map(|node| node.is_removed).collect();
    assert_eq!(removed, [false, true, true, false]);
}

#[test]
fn accessors_split_the_shared_lists_by_node() {
    let budget = RequestMemoryBudget::default();
    let (a, b, c) = (
        WireGuid::new(7, 1),
        WireGuid::new(7, 2),
        WireGuid::new(7, 3),
    );
    let skeleton = Skeleton {
        refs: vec![a, b, c],
        blob_refs: vec![5, 6],
        ref_spans: vec![span(2, 0, 1), span(2, 2, 1), span(3, 2, 3)],
        positions: "!ab".to_owned(),
        ..scan([], &budget)
    };
    let refs: Vec<_> = (0..4).map(|i| skeleton.refs_of(i)).collect();
    let none: &[WireGuid] = &[];
    assert_eq!(refs, [&[a, b][..], none, &[c], none]);
    let blobs: Vec<_> = (0..4).map(|i| skeleton.blob_refs_of(i)).collect();
    let none: &[u32] = &[];
    assert_eq!(blobs, [none, &[5, 6], none, none]);
    let positions: Vec<_> = (0..4).map(|i| skeleton.position_of(i)).collect();
    assert_eq!(positions, ["!", "", "ab", ""]);
    assert!(skeleton.refs_of(u32::MAX).is_empty());
}

#[test]
fn records_are_sorted_as_pass_one_sorts_them() {
    let budget = RequestMemoryBudget::default();
    let style = |kind: &str| KiwiValue::enum_named(kind);
    let records = [
        Record::new(0, "DOCUMENT"),
        Record::new(1, "CANVAS").under(0, "!"),
        internal_canvas(2).with("styleType", style("FILL")),
        Record::new(3, "VARIABLE_SET"),
        Record::new(4, "VARIABLE").with("styleType", style("FILL")),
        Record::new(5, "ROUNDED_RECTANGLE").with("styleType", style("GRID")),
        Record::new(6, "CANVAS").with("styleType", style("FILL")),
        Record::new(7, "TEXT").with("styleType", style("NONE")),
    ];
    let skeleton = scan(records, &budget);
    let classes: Vec<_> = skeleton.nodes.iter().map(|node| node.class).collect();
    assert_eq!(
        classes,
        [
            RecordClass::Document,
            RecordClass::Canvas,
            RecordClass::InternalCanvas,
            RecordClass::VariableSet,
            RecordClass::Variable,
            RecordClass::Style,
            RecordClass::Style,
            RecordClass::Scene,
        ]
    );
    assert_eq!(skeleton.nodes[1].parent, Some(WireGuid::new(1, 0)));
    assert_eq!(skeleton.position_of(1), "!");
    assert_eq!(skeleton.nodes[1].range.offset, skeleton.nodes[0].range.len);
}

#[test]
fn a_record_without_a_guid_is_kept_out_of_every_index() {
    let schema = try_default_fig_schema().unwrap();
    let budget = RequestMemoryBudget::default();
    let value = object([("type", KiwiValue::enum_named("FRAME"))]);
    let bytes = encode_message(schema, "NodeChange", &value).unwrap();
    let mut builder = SkeletonBuilder::new(schema, &budget).unwrap();
    let range = WireByteRange::default();
    builder.push_record(&bytes, range, 0).unwrap();
    assert!(matches!(
        builder.push_record(&bytes, range, 2),
        Err(DesignError::Internal(_))
    ));
    let truncated = &bytes[..bytes.len() - 1];
    assert!(builder.push_record(truncated, range, 1).is_err());
    let trailing = [&bytes[..], &[0]].concat();
    assert!(builder.push_record(&trailing, range, 1).is_err());

    let skeleton = builder.finish().unwrap();
    assert_eq!(skeleton.nodes[0].class, RecordClass::Other);
    assert_eq!(skeleton.live_record(WireGuid::default()), None);
}

#[test]
fn unfollowed_fields_give_blobs_but_no_references() {
    let budget = RequestMemoryBudget::default();
    let path = object([("guids", list([guid(2)]))]);
    let glyph = object([("commandsBlob", KiwiValue::Uint(6))]);
    let geometry = object([("commandsBlob", KiwiValue::Uint(4))]);
    let override_of = object([("guidPath", path), ("overriddenSymbolID", guid(3))]);
    let symbol = object([
        ("symbolID", guid(4)),
        ("symbolOverrides", list([override_of])),
    ]);
    let interaction = object([("id", guid(2))]);
    let record = Record::new(1, "INSTANCE")
        .with("symbolData", symbol)
        .with("overrideKey", guid(2))
        .with("publishID", guid(2))
        .with("detachedSymbolId", object([("guid", guid(2))]))
        .with("ancestorPathBeforeDeletion", list([guid(2)]))
        .with("prototypeInteractions", list([interaction]))
        .with("fillGeometry", list([geometry.clone(), geometry]))
        .with("derivedTextData", object([("glyphs", list([glyph]))]))
        .with("strokeBrushGuid", guid(99))
        .drawn_with(5);
    let mut records = vec![record];
    records.extend((2..5).map(|id| Record::new(id, "SYMBOL")));
    let skeleton = scan(records, &budget);
    assert_eq!(refs(&skeleton, 0), [3, 4]);
    assert_eq!(skeleton.blob_refs_of(0), [5, 6]);
}

#[test]
fn stored_outlines_are_kept_only_where_they_are_drawn() {
    let budget = RequestMemoryBudget::default();
    let outline = |blob| list([object([("commandsBlob", KiwiValue::Uint(blob))])]);
    let shape = |node_type: &str| {
        Record::new(1, node_type)
            .with("fillGeometry", outline(1))
            .with("strokeGeometry", outline(2))
    };
    let blobs = |record: Record| scan([record], &budget).blob_refs_of(0).to_vec();
    let dashes = |record: Record| record.with("dashPattern", list([KiwiValue::Float(4.0)]));

    for plain in [
        "FRAME",
        "SECTION",
        "RECTANGLE",
        "ROUNDED_RECTANGLE",
        "ELLIPSE",
        "LINE",
        "SYMBOL",
        "INSTANCE",
    ] {
        assert_eq!(blobs(shape(plain)), [0_u32; 0], "{plain}");
        assert_eq!(blobs(dashes(shape(plain))), [2], "dashed {plain}");
        let solid = shape(plain).with("dashPattern", list([]));
        assert_eq!(blobs(solid), [0_u32; 0], "{plain} without dashes");
        let float = KiwiValue::Float;
        let smooth = shape(plain).with("cornerSmoothing", float(0.6));
        assert_eq!(blobs(smooth.clone()), [0_u32; 0], "{plain} is square");
        let round = shape(plain).with("cornerRadius", float(4.0));
        assert_eq!(blobs(round.clone()), [0_u32; 0], "{plain} is not smooth");
        assert_eq!(blobs(round.with("cornerSmoothing", float(0.0))), [0_u32; 0]);
        for radius in ["cornerRadius", "rectangleBottomLeftCornerRadius"] {
            let corner = smooth.clone().with(radius, float(4.0));
            assert_eq!(blobs(corner), [2], "smooth {plain} with {radius}");
        }
    }
    for kept in [
        "VECTOR",
        "BOOLEAN_OPERATION",
        "STAR",
        "REGULAR_POLYGON",
        "TEXT",
    ] {
        assert_eq!(blobs(shape(kept)), [1, 2], "{kept}");
    }

    // A blob that something else in the record names too stays.
    assert_eq!(blobs(shape("FRAME").drawn_with(2)), [2]);
    let glyph = object([("commandsBlob", KiwiValue::Uint(6))]);
    let derived = object([
        ("fillGeometry", outline(3)),
        ("strokeGeometry", outline(4)),
        ("derivedTextData", object([("glyphs", list([glyph]))])),
    ]);
    let instance = Record::new(1, "INSTANCE").with("derivedSymbolData", list([derived]));
    assert_eq!(blobs(instance), [4, 6]);
}

#[test]
fn derived_stroke_outlines_stay_whatever_happens_to_the_own_ones() {
    let budget = RequestMemoryBudget::default();
    let outline = |blob| object([("commandsBlob", KiwiValue::Uint(blob))]);
    let row = |strokes| object([("strokeGeometry", strokes)]);
    let rows = list([
        row(list([outline(5), outline(4)])),
        row(list([outline(4)])),
        row(list([])),
        row(list([outline(2), outline(7)])),
    ]);
    let instance = Record::new(1, "INSTANCE")
        .with("fillGeometry", list([outline(1)]))
        .with("strokeGeometry", list([outline(2), outline(3)]))
        .with("derivedSymbolData", rows);
    let blobs = |record: Record| scan([record], &budget).blob_refs_of(0).to_vec();
    assert_eq!(blobs(instance.clone()), [2, 4, 5, 7]);
    let dashed = instance.with("dashPattern", list([KiwiValue::Float(4.0)]));
    assert_eq!(blobs(dashed), [2, 3, 4, 5, 7]);
}

#[test]
fn only_what_the_import_turns_into_a_binding_binds() {
    let budget = RequestMemoryBudget::default();
    let paint = || {
        object([
            ("type", KiwiValue::enum_named("SOLID")),
            ("colorVar", alias(9)),
        ])
    };
    let entry = object([("variableData", alias(9))]);
    let bound = object([("entries", list([entry]))]);
    let run = object([("fillPaints", list([paint()]))]);
    let text = object([("styleOverrideTable", list([run.clone()]))]);
    let frame = |id| Record::new(id, "FRAME");
    let unset = object([
        ("sessionID", KiwiValue::Uint(u32::MAX)),
        ("localID", KiwiValue::Uint(u32::MAX)),
    ]);
    let shadow = object([("colorVar", alias(9))]);
    let records = [
        frame(1).styled(9),
        frame(2).with("strokePaints", list([paint()])),
        frame(3).with("variableConsumptionMap", bound),
        frame(4).with("textData", text),
        frame(5).with("inheritFillStyleID", unset),
        frame(6).with("derivedSymbolData", list([run])),
        frame(7).with("effects", list([shadow])),
        frame(8),
    ];
    let skeleton = scan(records, &budget);
    let binds: Vec<_> = skeleton.nodes.iter().map(|node| node.binds).collect();
    assert_eq!(binds, [true, true, true, true, false, false, true, false]);
}

#[test]
fn semantic_ids_equal_those_of_a_full_import() {
    let budget = RequestMemoryBudget::default();
    let symbol = |id| Record::new(id, "SYMBOL");
    let records = [
        Record::new(0, "DOCUMENT"),
        Record::new(1, "CANVAS").under(0, "!"),
        internal_canvas(2).under(0, "~"),
        // Only on the internal canvas, so it is imported last although it is stored first.
        symbol(10).under(2, "!").named("chip"),
        // Repeats the visible `1:30`.
        symbol(20).under(2, "\"").named("card"),
        Record::new(21, "TEXT").under(20, "!").named("label"),
        symbol(30).under(1, "!").named("card"),
        Record::new(31, "TEXT").under(30, "!").named("label"),
        Record::new(32, "FRAME").under(1, "\"").named("chip"),
        Record::new(33, "FRAME").under(1, "#").named("label"),
        Record::new(34, "FRAME").under(2, "#").named("stray"),
        Record::new(35, "FRAME").under(1, "$").named("gone"),
        Record::new(35, "FRAME").removed(),
    ];
    let skeleton = scan(records, &budget);
    assert_eq!(
        ids(&skeleton),
        [
            (10, "chip-g1-10"),
            (30, "card"),
            (31, "label"),
            (32, "chip"),
            (33, "label-g1-33"),
        ]
    );
    assert_eq!(skeleton.visible_twin(4), Some(6));
    assert_eq!(skeleton.visible_twin(3), None);
}

#[test]
fn scoped_semantic_ids_stay_distinct_and_disambiguate_exact_duplicates() {
    let budget = RequestMemoryBudget::default();
    let symbol = |id| Record::new(id, "SYMBOL");
    let records = [
        Record::new(0, "DOCUMENT"),
        Record::new(1, "CANVAS")
            .under(0, "!")
            .named("main@screens:home.akd"),
        Record::new(2, "CANVAS")
            .under(0, "\"")
            .named("main@screens:settings.akd"),
        internal_canvas(3).under(0, "~"),
        symbol(10).under(3, "!").named("card@components:card.akd"),
        symbol(11).under(3, "\"").named("card@components:other.akd"),
        symbol(20).under(1, "!").named("card@components:card.akd"),
        Record::new(21, "TEXT")
            .under(20, "!")
            .named("title@components:card.akd"),
        Record::new(30, "FRAME")
            .under(1, "\"")
            .named("header@screens:home.akd"),
        Record::new(31, "FRAME")
            .under(2, "!")
            .named("header@screens:settings.akd"),
        Record::new(32, "FRAME").under(2, "\"").named("header"),
        Record::new(33, "FRAME")
            .under(2, "#")
            .named("header@screens:home.akd"),
        Record::new(34, "FRAME")
            .under(2, "$")
            .named("header@bad/path"),
    ];
    let skeleton = scan(records, &budget);
    assert_eq!(
        ids(&skeleton),
        [
            (1, "main@screens:home.akd"),
            (2, "main@screens:settings.akd"),
            (11, "card@components:other.akd"),
            (20, "card@components:card.akd"),
            (21, "title@components:card.akd"),
            (30, "header@screens:home.akd"),
            (31, "header@screens:settings.akd"),
            (32, "header"),
            (33, "header-g1-33"),
        ]
    );
    assert_eq!(skeleton.visible_twin(4), Some(6));
    assert_eq!(skeleton.visible_twin(5), None);
    assert_eq!(
        skeleton.semantic_ids[&WireGuid::new(1, 30)]
            .source_id()
            .as_str(),
        "header"
    );
    assert_eq!(
        skeleton.semantic_ids[&WireGuid::new(1, 33)]
            .source_id()
            .as_str(),
        "header-g1-33"
    );
}

#[test]
fn a_small_budget_is_respected_and_released() {
    let budget = RequestMemoryBudget::default();
    let skeleton = scan([Record::new(1, "FRAME").named("card")], &budget);
    assert_eq!(budget.current_bytes(), skeleton.reservation.bytes());
    assert!(skeleton.reservation.bytes() >= size_of::<SkeletonNode>());
    drop(skeleton);
    assert_eq!(budget.current_bytes(), 0);
    let schema = try_default_fig_schema().unwrap();
    assert!(SkeletonBuilder::new(schema, &RequestMemoryBudget::new(64)).is_err());
}
