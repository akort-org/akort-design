use super::*;
use crate::kiwi::convert::utf::{guid_to_kiwi, matrix_to_kiwi, vector_to_kiwi};
use crate::kiwi::schema_table::try_default_fig_schema;

fn obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    let owned = entries.map(|(k, v)| (k.to_owned(), v));
    KiwiValue::Object(BTreeMap::from(owned))
}

fn derived_entry(layout_size: (f32, f32), extra: Vec<(&str, KiwiValue)>) -> KiwiValue {
    let leaf = guid_to_kiwi(WireGuid::new(1, 11));
    let glyph = obj([("commandsBlob", KiwiValue::Uint(0))]);
    let text = obj([
        ("layoutSize", vector_to_kiwi(layout_size.0, layout_size.1)),
        ("glyphs", KiwiValue::Array(vec![glyph])),
    ]);
    let mut fields = BTreeMap::from([
        (
            "guidPath".to_owned(),
            obj([("guids", KiwiValue::Array(vec![leaf]))]),
        ),
        ("derivedTextData".to_owned(), text),
    ]);
    fields.extend(extra.into_iter().map(|(k, v)| (k.to_owned(), v)));
    KiwiValue::Object(fields)
}

fn capture(fields: BTreeMap<String, KiwiValue>) -> PreservedFigData {
    capture_as(CaptureMode::Full, fields)
}

fn capture_as(mode: CaptureMode, fields: BTreeMap<String, KiwiValue>) -> PreservedFigData {
    let schema = try_default_fig_schema().expect("schema");
    let budget = RequestMemoryBudget::default();
    let mut res = budget.try_reserve(0).expect("reservation");
    let mut preserved = PreservedFigData::default();
    capture_preserved_fields(
        schema,
        &KiwiValue::Object(fields),
        WireGuid::new(1, 20),
        mode,
        &mut preserved,
        &budget,
        &mut res,
    )
    .expect("capture");
    assert_eq!(res.bytes(), budget.current_bytes());
    preserved
}

fn captured_text(entry: KiwiValue) -> DerivedSymbolText {
    let entries = KiwiValue::Array(vec![entry]);
    let preserved = capture(BTreeMap::from([("derivedSymbolData".to_owned(), entries)]));
    preserved.derived_symbol_text["1:20/1:11"].clone()
}

fn moved_to(m02: f32, m12: f32) -> Transform2D {
    Transform2D {
        m02,
        m12,
        ..Transform2D::identity()
    }
}

#[test]
fn derived_text_offset_is_the_entry_translation() {
    let offset = |t: Transform2D| {
        let entry = derived_entry((10.0, 5.0), vec![("transform", matrix_to_kiwi(t))]);
        captured_text(entry).transform_offset
    };
    assert_eq!(offset(moved_to(12.5, -3.0)), Some([12.5, -3.0]));
    assert_eq!(offset(moved_to(f32::NAN, 4.0)), None);
    assert_eq!(offset(moved_to(4.0, f32::INFINITY)), None);
    let broken_scale = Transform2D {
        m00: f32::NAN,
        ..moved_to(7.0, 8.0)
    };
    assert_eq!(offset(broken_scale), Some([7.0, 8.0]));
}

#[test]
fn derived_text_offset_is_absent_without_a_translation() {
    let bare = captured_text(derived_entry((10.0, 5.0), vec![]));
    assert_eq!(bare.transform_offset, None);
    let partial = obj([("m12", KiwiValue::Float(3.0))]);
    let entry = derived_entry((10.0, 5.0), vec![("transform", partial)]);
    assert_eq!(captured_text(entry).transform_offset, None);
}

#[test]
fn non_finite_derived_layout_size_is_absent_or_taken_from_the_entry() {
    let broken = captured_text(derived_entry((f32::NAN, 20.0), vec![]));
    assert_eq!(broken.layout_width, None);
    assert_eq!(broken.layout_height, Some(20.0));

    let size = vec![("size", vector_to_kiwi(30.0, 40.0))];
    let from_entry = captured_text(derived_entry((f32::NAN, 20.0), size));
    assert_eq!(from_entry.layout_width, Some(30.0));
    assert_eq!(from_entry.layout_height, Some(40.0));
}

#[test]
fn a_render_only_capture_leaves_out_only_what_an_export_reads() {
    let text = |value: &str| KiwiValue::String(value.to_owned());
    let glyph = |blob| obj([("commandsBlob", KiwiValue::Uint(blob))]);
    let glyphs = KiwiValue::Array([4, 2, 4].map(glyph).into());
    let plugin = obj([
        ("pluginID", text("other")),
        ("key", text("k")),
        ("value", text("v")),
    ]);
    let fields = BTreeMap::from([
        ("size".to_owned(), vector_to_kiwi(8.0, 9.0)),
        (
            "derivedTextData".to_owned(),
            obj([
                ("glyphs", glyphs),
                ("truncationStartIndex", KiwiValue::Int(2)),
            ]),
        ),
        ("pluginData".to_owned(), KiwiValue::Array(vec![plugin])),
    ]);
    let mut full = capture_as(CaptureMode::Full, fields.clone());
    let render_only = capture_as(CaptureMode::RenderOnly, fields);
    let derived = full.derived_text.values_mut().next().expect("derived text");
    assert_eq!((derived.glyphs.len(), derived.glyph_blobs.len()), (3, 2));
    assert!(!std::mem::take(&mut derived.raw_kiwi_bytes).is_empty());
    derived.glyph_blobs.clear();
    assert_eq!(std::mem::take(&mut full.plugin_data).len(), 1);
    assert_eq!(render_only, full);
}

#[test]
fn a_blank_layout_is_captured_in_both_modes() {
    let line = obj([
        ("position", vector_to_kiwi(0.0, 12.0)),
        ("width", KiwiValue::Float(0.0)),
        ("lineY", KiwiValue::Float(0.0)),
        ("lineHeight", KiwiValue::Float(16.0)),
        ("lineAscent", KiwiValue::Float(12.0)),
        ("firstCharacter", KiwiValue::Uint(0)),
        ("endCharacter", KiwiValue::Uint(1)),
    ]);
    let size = ("layoutSize", vector_to_kiwi(30.0, 16.0));
    let lines = ("baselines", KiwiValue::Array(vec![line]));
    let inkless = obj([("firstCharacter", KiwiValue::Uint(0))]);
    let glyphs = ("glyphs", KiwiValue::Array(vec![inkless]));
    let blank = obj([size.clone(), lines.clone()]);
    let no_lines = obj([size.clone()]);
    let blobless = obj([size, lines, glyphs]);
    for mode in [CaptureMode::Full, CaptureMode::RenderOnly] {
        for (text, is_blank) in [(&blank, true), (&no_lines, false), (&blobless, false)] {
            let entry = derived_entry((1.0, 1.0), vec![("derivedTextData", text.clone())]);
            let entries = KiwiValue::Array(vec![entry]);
            let fields = BTreeMap::from([
                ("derivedTextData".to_owned(), text.clone()),
                ("derivedSymbolData".to_owned(), entries),
            ]);
            let preserved = capture_as(mode, fields);
            let own = &preserved.derived_text[&WireGuid::new(1, 20)];
            assert_eq!((own.is_blank_layout, own.glyphs.len()), (is_blank, 0));
            let expected = is_blank.then(|| DerivedSymbolText {
                layout_width: Some(30.0),
                layout_height: Some(16.0),
                is_blank_layout: true,
                ..DerivedSymbolText::default()
            });
            let symbol = preserved.derived_symbol_text.get("1:20/1:11");
            assert_eq!(symbol, expected.as_ref());
        }
    }
}

#[test]
fn saved_geometry_is_always_finite() {
    let transform = Transform2D {
        m00: f32::NAN,
        ..moved_to(f32::NEG_INFINITY, 9.0)
    };
    let preserved = capture(BTreeMap::from([
        ("size".to_owned(), vector_to_kiwi(f32::NAN, 24.0)),
        ("transform".to_owned(), matrix_to_kiwi(transform)),
    ]));
    let saved = preserved.saved_geometry[&WireGuid::new(1, 20)];
    assert_eq!((saved.size_x, saved.size_y), (0.0, 24.0));
    assert_eq!(saved.transform, moved_to(0.0, 9.0));
}
