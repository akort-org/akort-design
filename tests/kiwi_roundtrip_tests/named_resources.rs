//! Resources that share a display name (lane p0-a).
use std::collections::BTreeMap;

use akort_design::ir::{
    AkDesignDocument, AssetStore, ColorRgba, PaintKind, VariableCollection, VariableValue,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, build_compact_wire_store, decode_binary_schema,
    decode_fig_container, decode_message, is_zip_archive, read_zip_archive,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::traits::FigCompiler;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi};

/// Session of every resource record in these fixtures.
const S: u32 = 5;

type Extra = Vec<(&'static str, KiwiValue)>;

struct WireRecord {
    bytes: Vec<u8>,
    node: KiwiValue,
}

/// Every record's exact `NodeChange` bytes and their decoded form, by GUID.
fn wire_records(fig: &[u8]) -> BTreeMap<(u32, u32), Vec<WireRecord>> {
    let canvas = if is_zip_archive(fig) {
        read_zip_archive(fig).expect("read fig zip")["canvas.fig"].clone()
    } else {
        fig.to_vec()
    };
    let container = decode_fig_container(&canvas).expect("decode canvas.fig");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let budget = RequestMemoryBudget::default();
    let (store, _res) = build_compact_wire_store(
        &schema,
        &container.data_raw,
        &budget,
        &DesignLimits::default(),
    )
    .expect("scan message");
    store
        .node_slices
        .iter()
        .map(|(guid, slices)| {
            let records = slices
                .iter()
                .map(|slice| {
                    let range = slice.range.as_range().expect("record range");
                    let bytes = container.data_raw[range].to_vec();
                    let node = decode_message(&schema, "NodeChange", &bytes).expect("decode node");
                    WireRecord { bytes, node }
                })
                .collect();
            ((guid.session_id, guid.local_id), records)
        })
        .collect()
}

/// Asserts that every resource record except `edited` has the source bytes; returns how many were compared.
fn assert_same_resources(source: &[u8], compiled: &[u8], edited: &[u32]) -> usize {
    let (source, compiled) = (wire_records(source), wire_records(compiled));
    let resources = |records: &BTreeMap<(u32, u32), Vec<WireRecord>>| -> Vec<(u32, u32)> {
        records.keys().filter(|g| g.0 == S).copied().collect()
    };
    assert_eq!(resources(&source), resources(&compiled));
    let mut compared = 0;
    for guid in resources(&source) {
        if edited.contains(&guid.1) {
            continue;
        }
        let bytes = |records: &[WireRecord]| -> Vec<Vec<u8>> {
            records.iter().map(|r| r.bytes.clone()).collect()
        };
        assert_eq!(
            bytes(&source[&guid]),
            bytes(&compiled[&guid]),
            "record {guid:?} drifted from its source bytes"
        );
        compared += 1;
    }
    compared
}

fn only_record(records: &BTreeMap<(u32, u32), Vec<WireRecord>>, local: u32) -> &KiwiValue {
    let list = &records[&(S, local)];
    assert_eq!(list.len(), 1, "record count of {S}:{local}");
    &list[0].node
}

fn wire_name(node: &KiwiValue) -> &str {
    node.field("name")
        .and_then(KiwiValue::as_str)
        .expect("name")
}

fn import(fig: &[u8]) -> (AkDesignDocument, AssetStore) {
    KiwiFigCompiler::new().import_fig(fig).expect("import fig")
}

fn compile(doc: &AkDesignDocument, assets: &AssetStore) -> Vec<u8> {
    KiwiFigCompiler::new()
        .compile_fig(doc, assets, None)
        .expect("compile fig")
}

fn fig(resources: Vec<KiwiValue>) -> Vec<u8> {
    let page = vec![("parentIndex", mk_pi(0, 0, "!"))];
    let internal = vec![
        ("parentIndex", mk_pi(0, 0, "#")),
        ("internalOnly", KiwiValue::Bool(true)),
    ];
    let mut nodes = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(1, 1, "CANVAS", "Page 1", page),
        mk_nc(0, 1, "CANVAS", "Internal Only Canvas", internal),
    ];
    nodes.extend(resources);
    encode_test_fig(nodes, vec![])
}

/// A record on the internal canvas; its position follows its local id.
fn resource(local: u32, ty: &str, name: &str, extra: Extra) -> KiwiValue {
    let mut fields = vec![("parentIndex", mk_pi(0, 1, &format!("a{local:04}")))];
    fields.extend(extra);
    mk_nc(S, local, ty, name, fields)
}

fn soft_deleted() -> (&'static str, KiwiValue) {
    ("isSoftDeleted", KiwiValue::Bool(true))
}

fn library_key(key: &str) -> (&'static str, KiwiValue) {
    ("key", KiwiValue::String(key.to_owned()))
}

fn set(local: u32, name: &str, modes: &[(u32, &str)], mut extra: Extra) -> KiwiValue {
    let modes = modes
        .iter()
        .map(|&(id, mode)| {
            kv_obj([
                ("id", mk_guid(S, id)),
                ("name", KiwiValue::String(mode.to_owned())),
                ("sortPosition", KiwiValue::String(format!("a{id:04}"))),
            ])
        })
        .collect();
    extra.push(("variableSetModes", KiwiValue::Array(modes)));
    resource(local, "VARIABLE_SET", name, extra)
}

fn set_guid(local: u32) -> KiwiValue {
    kv_obj([("guid", mk_guid(S, local))])
}

fn data(ty: &str, value: (&str, KiwiValue)) -> KiwiValue {
    kv_obj([
        ("value", kv_obj([value])),
        ("dataType", KiwiValue::enum_named(ty)),
        ("resolvedDataType", KiwiValue::enum_named("FLOAT")),
    ])
}

fn float(value: f32) -> KiwiValue {
    data("FLOAT", ("floatValue", KiwiValue::Float(value)))
}

fn alias(local: u32) -> KiwiValue {
    let target = kv_obj([("guid", mk_guid(S, local))]);
    data("ALIAS", ("alias", target))
}

fn expression() -> KiwiValue {
    let sum = kv_obj([
        ("expressionFunction", KiwiValue::enum_named("ADDITION")),
        (
            "expressionArguments",
            KiwiValue::Array(vec![float(1.0), float(2.0)]),
        ),
    ]);
    data("EXPRESSION", ("expressionValue", sum))
}

fn variable(local: u32, set_id: KiwiValue, name: &str, values: Vec<(u32, KiwiValue)>) -> KiwiValue {
    let entries = values
        .into_iter()
        .map(|(mode, value)| kv_obj([("modeID", mk_guid(S, mode)), ("variableData", value)]))
        .collect();
    let extra = vec![
        ("variableSetID", set_id),
        ("variableResolvedType", KiwiValue::enum_named("FLOAT")),
        (
            "variableDataValues",
            kv_obj([("entries", KiwiValue::Array(entries))]),
        ),
    ];
    resource(local, "VARIABLE", name, extra)
}

fn fill_style(local: u32, name: &str, (r, g, b): (f32, f32, f32)) -> KiwiValue {
    let color = kv_obj([
        ("r", KiwiValue::Float(r)),
        ("g", KiwiValue::Float(g)),
        ("b", KiwiValue::Float(b)),
        ("a", KiwiValue::Float(1.0)),
    ]);
    let paint = kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", color),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ]);
    let extra = vec![
        ("styleType", KiwiValue::enum_named("FILL")),
        ("fillPaints", KiwiValue::Array(vec![paint])),
    ];
    resource(local, "RECTANGLE", name, extra)
}

const COLLIDING_RECORDS: usize = 12;

/// Equal names at every level; 5:22 precedes 5:21 so that record order, not GUID order, decides.
fn colliding_fig() -> Vec<u8> {
    let nodes = vec![
        set(1, "Sizes", &[(101, "Old")], vec![soft_deleted()]),
        set(
            2,
            "Sizes",
            &[(201, "Compact"), (202, "Roomy")],
            vec![library_key("lib-sizes")],
        ),
        set(
            3,
            "Spacing",
            &[(301, "Library")],
            vec![library_key("lib-spacing")],
        ),
        set(4, "Spacing", &[(401, "Local")], vec![]),
        variable(11, set_guid(1), "Gap", vec![(101, float(1.0))]),
        variable(
            22,
            set_guid(2),
            "Gap",
            vec![(201, float(16.0)), (202, float(24.0))],
        ),
        variable(
            21,
            set_guid(2),
            "Gap",
            vec![(201, float(4.0)), (202, float(8.0))],
        ),
        variable(
            23,
            set_guid(2),
            "Link",
            vec![(201, alias(21)), (202, alias(22))],
        ),
        variable(31, set_guid(3), "Inset", vec![(301, float(30.0))]),
        variable(41, set_guid(4), "Inset", vec![(401, float(40.0))]),
        fill_style(51, "Brand", (1.0, 0.0, 0.0)),
        fill_style(52, "Brand", (0.0, 0.0, 1.0)),
    ];
    assert_eq!(nodes.len(), COLLIDING_RECORDS);
    fig(nodes)
}

fn mode_names(collection: &VariableCollection) -> Vec<&str> {
    collection.modes.iter().map(|m| m.name.as_str()).collect()
}

/// Mode names and values of one variable, in mode order.
fn values<'a>(
    doc: &'a AkDesignDocument,
    collection: &str,
    variable: &str,
) -> Vec<(&'a str, &'a VariableValue)> {
    let collection = &doc.collections[collection];
    let def = &collection.variables[variable];
    assert_eq!(def.name, variable);
    assert_eq!(def.values_by_mode.len(), collection.modes.len());
    collection
        .modes
        .iter()
        .map(|mode| (mode.name.as_str(), &def.values_by_mode[&mode.id]))
        .collect()
}

fn solid(doc: &AkDesignDocument, style: &str) -> ColorRgba {
    let style_def = &doc.styles[style];
    assert_eq!(style_def.name, style);
    assert_eq!(style_def.paints.len(), 1);
    match &style_def.paints[0].kind {
        PaintKind::Solid { color, .. } => *color,
        other => panic!("`{style}` is not solid: {other:?}"),
    }
}

fn keys<V>(map: &BTreeMap<String, V>) -> Vec<&str> {
    map.keys().map(String::as_str).collect()
}

fn diagnostic_count(doc: &AkDesignDocument, code: &str) -> u64 {
    let preserved = doc.preserved.as_ref().expect("preserved");
    let entries = preserved.import_diagnostics().entries();
    entries.get(code).map_or(0, |entry| entry.count)
}

#[test]
fn equal_names_keep_their_own_modes_and_values() {
    let (doc, _) = import(&colliding_fig());

    // Live library beats soft-deleted local; local beats library when both are live.
    assert_eq!(
        keys(&doc.collections),
        ["Sizes", "Sizes-g5-1", "Spacing", "Spacing-g5-3"]
    );
    for (key, collection) in &doc.collections {
        assert_eq!(&collection.name, key);
    }
    assert_eq!(mode_names(&doc.collections["Sizes"]), ["Compact", "Roomy"]);
    assert_eq!(mode_names(&doc.collections["Sizes-g5-1"]), ["Old"]);
    assert_eq!(mode_names(&doc.collections["Spacing"]), ["Local"]);
    assert_eq!(mode_names(&doc.collections["Spacing-g5-3"]), ["Library"]);

    assert_eq!(
        keys(&doc.collections["Sizes"].variables),
        ["Gap", "Gap-g5-21", "Link"]
    );
    let float = VariableValue::Float;
    assert_eq!(
        values(&doc, "Sizes", "Gap"),
        [("Compact", &float(16.0)), ("Roomy", &float(24.0))]
    );
    assert_eq!(
        values(&doc, "Sizes", "Gap-g5-21"),
        [("Compact", &float(4.0)), ("Roomy", &float(8.0))]
    );
    let link = |name: &str| VariableValue::Alias {
        collection: "Sizes".to_owned(),
        name: name.to_owned(),
    };
    assert_eq!(
        values(&doc, "Sizes", "Link"),
        [("Compact", &link("Gap-g5-21")), ("Roomy", &link("Gap"))]
    );

    // Names only have to be unique inside one set.
    assert_eq!(values(&doc, "Sizes-g5-1", "Gap"), [("Old", &float(1.0))]);
    assert_eq!(values(&doc, "Spacing", "Inset"), [("Local", &float(40.0))]);
    assert_eq!(
        values(&doc, "Spacing-g5-3", "Inset"),
        [("Library", &float(30.0))]
    );

    assert_eq!(keys(&doc.styles), ["Brand", "Brand-g5-52"]);
    assert_eq!(solid(&doc, "Brand"), ColorRgba::new(1.0, 0.0, 0.0, 1.0));
    assert_eq!(
        solid(&doc, "Brand-g5-52"),
        ColorRgba::new(0.0, 0.0, 1.0, 1.0)
    );
}

#[test]
fn unchanged_equal_names_compile_to_the_source_bytes() {
    let source = colliding_fig();
    let (doc, assets) = import(&source);
    let compiled = compile(&doc, &assets);

    assert_eq!(
        assert_same_resources(&source, &compiled, &[]),
        COLLIDING_RECORDS
    );
    for record in wire_records(&compiled).values().flatten() {
        let name = wire_name(&record.node);
        assert!(!name.contains("-g5-"), "suffix leaked to the wire: {name}");
    }
}

#[test]
fn edited_suffixed_variable_keeps_its_wire_name() {
    let source = colliding_fig();
    let (mut doc, assets) = import(&source);
    let compact = doc.collections["Sizes"].modes[0].id.clone();
    let edited = doc
        .collections
        .get_mut("Sizes")
        .and_then(|c| c.variables.get_mut("Gap-g5-21"))
        .expect("suffixed variable");
    edited
        .values_by_mode
        .insert(compact, VariableValue::Float(99.0));
    let compiled = compile(&doc, &assets);

    assert_eq!(
        assert_same_resources(&source, &compiled, &[21]),
        COLLIDING_RECORDS - 1
    );
    let records = wire_records(&compiled);
    let node = only_record(&records, 21);
    assert_eq!(wire_name(node), "Gap");
    let entries = node
        .field("variableDataValues")
        .and_then(|v| v.field("entries"))
        .and_then(KiwiValue::as_array)
        .expect("entries");
    let mut written: Vec<(u32, f32)> = entries
        .iter()
        .map(|entry| {
            let mode = entry.field("modeID").and_then(|m| m.field("localID"));
            let value = entry
                .field("variableData")
                .and_then(|d| d.field("value"))
                .and_then(|v| v.field("floatValue"));
            (
                mode.and_then(KiwiValue::as_u32).expect("mode"),
                value.and_then(KiwiValue::as_f32).expect("float"),
            )
        })
        .collect();
    written.sort_by_key(|&(mode, _)| mode);
    assert_eq!(written, [(201, 99.0), (202, 8.0)]);

    let (reimported, _) = import(&compiled);
    assert_eq!(reimported.collections, doc.collections);
}

#[test]
fn unsupported_value_and_its_alias_are_reported_and_preserved() {
    let source = fig(vec![
        set(1, "Numbers", &[(101, "Base")], vec![]),
        variable(11, set_guid(1), "Plain", vec![(101, float(1.0))]),
        variable(12, set_guid(1), "Sum", vec![(101, expression())]),
        variable(13, set_guid(1), "SumLink", vec![(101, alias(12))]),
    ]);
    let (doc, assets) = import(&source);

    assert_eq!(keys(&doc.collections["Numbers"].variables), ["Plain"]);
    assert_eq!(diagnostic_count(&doc, "VariableValueUnsupported"), 1);
    assert_eq!(diagnostic_count(&doc, "VariableAliasMissing"), 1);
    let compiled = compile(&doc, &assets);
    assert_eq!(assert_same_resources(&source, &compiled, &[]), 4);
}

#[test]
fn variables_without_an_imported_set_are_reported_and_preserved() {
    let library_set = kv_obj([(
        "assetRef",
        kv_obj([
            ("key", KiwiValue::String("lib-numbers".to_owned())),
            ("version", KiwiValue::String("1:2".to_owned())),
        ]),
    )]);
    let source = fig(vec![
        set(1, "Numbers", &[(101, "Base")], vec![]),
        variable(11, set_guid(1), "Plain", vec![(101, float(1.0))]),
        variable(12, set_guid(999), "Orphan", vec![(101, float(2.0))]),
        variable(13, library_set, "FromLibrary", vec![(101, float(3.0))]),
    ]);
    let (doc, assets) = import(&source);

    assert_eq!(keys(&doc.collections), ["Numbers"]);
    assert_eq!(keys(&doc.collections["Numbers"].variables), ["Plain"]);
    assert_eq!(diagnostic_count(&doc, "VariableSetMissing"), 1);
    assert_eq!(diagnostic_count(&doc, "LibraryVariableSkipped"), 1);
    let compiled = compile(&doc, &assets);
    assert_eq!(assert_same_resources(&source, &compiled, &[]), 4);
}
