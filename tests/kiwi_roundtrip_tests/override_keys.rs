//! Override key roundtrip tests.
use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, AssetStore, EllipseArc, ExpandedInstance, InstanceOverride,
    LayerFontOverride, LayerOverride, LayerPaddingOverride, LayerSizingOverride,
    LayerSpacingOverride, LayerTextBoxOverride, LineList, ListStyle, NodeId, NodeRecord,
    OccurrenceId, OverrideValue, ParseMode, PreservedFigData, SizingMode, VariableCollection,
    VariableDef, VariableMode, VariableType, VariableValue,
};
use akort_design::kiwi::{
    KiwiFigCompiler, KiwiValue, decode_binary_schema, decode_fig_container, decode_message,
    read_zip_archive,
};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::linker::{link_project, load_project_graph};
use akort_design::raster::RenderBackend;
use akort_design::scene::expand_subtree;
use akort_design::split_io::split_import;
use akort_design::traits::FigCompiler;
use akort_design::variables::{resolve_document_bindings, resolve_view_bindings};
use akort_design::vcs::{merge_scenes, validate_document_invariants};
use tempfile::TempDir;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type Extra = Vec<(&'static str, KiwiValue)>;

const KEY_A: u32 = 100;
const KEY_SLOT: u32 = 200;
const UNRESOLVED: &str = "UnresolvedOverridePath";
const NON_FINITE: &str = "NonFiniteSizeSanitized";

fn float(value: f32) -> KiwiValue {
    KiwiValue::Float(value)
}

fn text(value: &str) -> KiwiValue {
    KiwiValue::String(value.to_owned())
}

fn override_key(local: u32) -> (&'static str, KiwiValue) {
    ("overrideKey", mk_guid(9, local))
}

/// A node whose imported id is `id`, through the semantic id plugin entry.
fn layer_nc(local: u32, parent: u32, ty: &str, id: &str, extra: Extra) -> KiwiValue {
    let entry = kv_obj([
        ("pluginID", text("akort.design")),
        ("key", text("semantic_id")),
        ("value", text(id)),
    ]);
    let mut fields: Extra = vec![
        ("parentIndex", mk_pi(1, parent, &format!("{local:06}"))),
        ("size", mk_sz(100.0, 40.0)),
        ("pluginData", KiwiValue::Array(vec![entry])),
    ];
    for (name, value) in extra {
        fields.retain(|(existing, _)| *existing != name);
        fields.push((name, value));
    }
    mk_nc(1, local, ty, id, fields)
}

fn fig(nodes: Vec<KiwiValue>, blobs: Vec<Vec<u8>>) -> Vec<u8> {
    let page_id = kv_obj([
        ("pluginID", text("akort.design")),
        ("key", text("semantic_id")),
        ("value", text("page1")),
    ]);
    let page = vec![
        ("parentIndex", mk_pi(0, 0, "!")),
        ("pluginData", KiwiValue::Array(vec![page_id])),
    ];
    let mut all = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(1, 1, "CANVAS", "Page 1", page),
    ];
    all.extend(nodes);
    encode_test_fig(all, blobs)
}

fn guid_path(path: &[(u32, u32)]) -> KiwiValue {
    let guids = path.iter().map(|&(s, l)| mk_guid(s, l)).collect();
    kv_obj([("guids", KiwiValue::Array(guids))])
}

fn row(path: &[(u32, u32)], fields: Extra) -> KiwiValue {
    let mut map: BTreeMap<String, KiwiValue> =
        fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    map.insert("guidPath".to_owned(), guid_path(path));
    KiwiValue::Object(map)
}

fn text_row(path: &[(u32, u32)], value: &str) -> KiwiValue {
    let data = kv_obj([("characters", text(value))]);
    row(path, vec![("textData", data)])
}

fn symbol_data(symbol: u32, rows: Vec<KiwiValue>) -> (&'static str, KiwiValue) {
    let mut map = BTreeMap::from([("symbolID".to_owned(), mk_guid(1, symbol))]);
    if !rows.is_empty() {
        map.insert("symbolOverrides".to_owned(), KiwiValue::Array(rows));
    }
    ("symbolData", KiwiValue::Object(map))
}

fn instance_nc(local: u32, id: &str, symbol: u32, rows: Vec<KiwiValue>) -> KiwiValue {
    layer_nc(local, 1, "INSTANCE", id, vec![symbol_data(symbol, rows)])
}

fn text_nc(local: u32, parent: u32, id: &str, mut extra: Extra) -> KiwiValue {
    extra.push(("textData", kv_obj([("characters", text("Original"))])));
    layer_nc(local, parent, "TEXT", id, extra)
}

fn solid(r: f32) -> (&'static str, KiwiValue) {
    let color = kv_obj([
        ("r", float(r)),
        ("g", float(0.0)),
        ("b", float(0.0)),
        ("a", float(1.0)),
    ]);
    let paint = kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", color),
        ("opacity", float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ]);
    ("fillPaints", KiwiValue::Array(vec![paint]))
}

fn stroked() -> Extra {
    let (_, paints) = solid(0.5);
    vec![("strokePaints", paints), ("strokeWeight", float(1.0))]
}

fn import(bytes: &[u8]) -> (AkDesignDocument, AssetStore) {
    KiwiFigCompiler::new()
        .import_fig(bytes)
        .expect("import fig")
}

fn export(doc: &AkDesignDocument, assets: &AssetStore) -> Vec<u8> {
    KiwiFigCompiler::new()
        .compile_fig(doc, assets, None)
        .expect("compile fig")
}

fn wire_nodes(bytes: &[u8]) -> BTreeMap<(u32, u32), KiwiValue> {
    let canvas_owned;
    let canvas: &[u8] = if bytes.starts_with(b"PK") {
        let mut zip = read_zip_archive(bytes).expect("read fig zip");
        canvas_owned = zip.remove("canvas.fig").expect("canvas.fig");
        &canvas_owned
    } else {
        bytes
    };
    let container = decode_fig_container(canvas).expect("decode container");
    let schema = decode_binary_schema(&container.schema_raw).expect("decode schema");
    let message = decode_message(&schema, "Message", &container.data_raw).expect("decode message");
    let nodes = message.field("nodeChanges").and_then(KiwiValue::as_array);
    nodes
        .expect("nodeChanges")
        .iter()
        .map(|nc| {
            let guid = nc.field("guid").expect("guid");
            let part = |name| guid.field(name).and_then(KiwiValue::as_u32).expect("guid");
            ((part("sessionID"), part("localID")), nc.clone())
        })
        .collect()
}

fn wire_rows(bytes: &[u8], local: u32) -> Vec<KiwiValue> {
    wire_nodes(bytes)[&(1, local)]
        .field("symbolData")
        .and_then(|sd| sd.field("symbolOverrides"))
        .and_then(KiwiValue::as_array)
        .map(<[KiwiValue]>::to_vec)
        .unwrap_or_default()
}

fn node<'a>(doc: &'a AkDesignDocument, id: &str) -> &'a NodeRecord {
    doc.nodes
        .get(&NodeId::new(id))
        .unwrap_or_else(|| panic!("no node `{id}`"))
}

fn rename(doc: &mut AkDesignDocument, id: &str, name: &str) {
    doc.nodes.get_mut(&NodeId::new(id)).expect("node").name = name.to_owned();
}

fn ov(path: &str, value: OverrideValue) -> InstanceOverride {
    InstanceOverride {
        target_path: path.to_owned(),
        value,
    }
}

fn text_ov(path: &str, value: &str) -> InstanceOverride {
    ov(path, OverrideValue::Text(value.to_owned()))
}

fn expanded(doc: &AkDesignDocument, root: &str) -> Vec<ExpandedInstance> {
    expand_subtree(doc, &NodeId::new(root))
        .expect("expand")
        .into_values()
        .collect()
}

fn shown(doc: &AkDesignDocument, root: &str, source: &str) -> NodeRecord {
    expanded(doc, root)
        .into_iter()
        .find(|e| e.source_node_id == NodeId::new(source))
        .unwrap_or_else(|| panic!("`{source}` is not expanded in `{root}`"))
        .effective_node
}

fn shown_text(doc: &AkDesignDocument, root: &str, source: &str) -> String {
    shown(doc, root, source).text.expect("text").content
}

fn diagnostic_count(doc: &AkDesignDocument, code: &str) -> u64 {
    let preserved = doc.preserved.as_ref().expect("preserved");
    let entries = preserved.import_diagnostics().entries();
    entries.get(code).map_or(0, |entry| entry.count)
}

/// Two masters whose children share one override key, plus a key that equals a sibling GUID.
fn shared_key_fig(extra: Vec<KiwiValue>) -> Vec<u8> {
    let mut nodes = vec![
        layer_nc(10, 1, "SYMBOL", "a", vec![]),
        text_nc(11, 10, "a.label", vec![override_key(KEY_A)]),
        layer_nc(20, 1, "SYMBOL", "b", vec![]),
        text_nc(21, 20, "b.label", vec![override_key(KEY_A)]),
        layer_nc(30, 1, "SYMBOL", "c", vec![]),
        text_nc(31, 30, "c.real", vec![]),
        text_nc(32, 30, "c.decoy", vec![("overrideKey", mk_guid(1, 31))]),
        layer_nc(35, 1, "FRAME", "outside", vec![]),
        instance_nc(40, "ia", 10, vec![text_row(&[(9, KEY_A)], "for a")]),
        instance_nc(41, "ib", 20, vec![text_row(&[(9, KEY_A)], "for b")]),
        instance_nc(42, "ic", 30, vec![text_row(&[(1, 31)], "for real")]),
        instance_nc(43, "id", 10, vec![text_row(&[(1, 11)], "by guid")]),
    ];
    nodes.extend(extra);
    fig(nodes, vec![])
}

#[test]
fn override_key_resolves_in_the_master_of_each_instance_and_guid_wins() {
    let outside = instance_nc(44, "ie", 10, vec![text_row(&[(1, 35)], "outside")]);
    let (doc, _) = import(&shared_key_fig(vec![outside]));
    let overrides = |id: &str| node(&doc, id).instance_overrides.clone();
    assert_eq!(overrides("ia"), [text_ov("a.label", "for a")]);
    assert_eq!(overrides("ib"), [text_ov("b.label", "for b")]);
    assert_eq!(overrides("ic"), [text_ov("c.real", "for real")]);
    assert_eq!(overrides("id"), [text_ov("a.label", "by guid")]);
    assert_eq!(overrides("ie"), [text_ov("outside", "outside")]);
    assert_eq!(diagnostic_count(&doc, UNRESOLVED), 0);

    assert_eq!(shown_text(&doc, "ia", "a.label"), "for a");
    assert_eq!(shown_text(&doc, "ib", "b.label"), "for b");
    assert_eq!(shown_text(&doc, "ic", "c.real"), "for real");
    assert_eq!(shown_text(&doc, "ic", "c.decoy"), "Original");
}

fn nested_swap_fig() -> Vec<u8> {
    let slot = vec![override_key(KEY_SLOT), symbol_data(50, vec![])];
    let swap = row(
        &[(9, KEY_SLOT)],
        vec![("overriddenSymbolID", mk_guid(1, 60))],
    );
    let inner = text_row(&[(9, KEY_SLOT), (9, KEY_A)], "swapped");
    fig(
        vec![
            layer_nc(50, 1, "SYMBOL", "p", vec![]),
            text_nc(51, 50, "p.label", vec![override_key(KEY_A)]),
            layer_nc(60, 1, "SYMBOL", "q", vec![]),
            text_nc(61, 60, "q.label", vec![override_key(KEY_A)]),
            layer_nc(70, 1, "SYMBOL", "o", vec![]),
            layer_nc(71, 70, "INSTANCE", "o.slot", slot),
            instance_nc(80, "io", 70, vec![swap, inner]),
        ],
        vec![],
    )
}

#[test]
fn nested_swap_then_override_by_the_key_of_the_new_master() {
    let (doc, _) = import(&nested_swap_fig());
    let swap = OverrideValue::ComponentSwap(NodeId::new("q"));
    assert_eq!(
        node(&doc, "io").instance_overrides,
        [ov("o.slot", swap), text_ov("o.slot/q.label", "swapped")]
    );
    assert_eq!(diagnostic_count(&doc, UNRESOLVED), 0);
    assert_eq!(shown_text(&doc, "io", "q.label"), "swapped");
    let sources = expanded(&doc, "io");
    assert!(
        sources
            .iter()
            .all(|e| e.source_node_id != NodeId::new("p.label"))
    );
}

#[test]
fn unresolved_segments_are_one_diagnostic_entry_with_the_total_count() {
    let rows = vec![
        text_row(&[(9, 901)], "one"),
        text_row(&[(9, 902)], "two"),
        text_row(&[(9, 903), (9, 904)], "three and four"),
    ];
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "a", vec![]),
            text_nc(11, 10, "a.label", vec![]),
            instance_nc(40, "ia", 10, rows),
        ],
        vec![],
    );
    let (doc, _) = import(&bytes);
    let preserved = doc.preserved.as_ref().expect("preserved");
    let entries = preserved.import_diagnostics().entries();
    assert_eq!(entries.keys().collect::<Vec<_>>(), [UNRESOLVED]);
    assert_eq!(entries[UNRESOLVED].count, 4);
    assert_eq!(entries[UNRESOLVED].sample_node_ids, ["ia"]);
}

#[test]
fn keyed_rows_are_kept_verbatim_and_written_once_after_an_edit() {
    for (source, instance, local) in [
        (shared_key_fig(vec![]), "ia", 40),
        (nested_swap_fig(), "io", 80),
    ] {
        let expected = wire_rows(&source, local);
        let (mut doc, assets) = import(&source);
        let untouched = export(&doc, &assets);
        for other in wire_nodes(&source).keys().filter(|(s, _)| *s == 1) {
            assert_eq!(
                wire_rows(&untouched, other.1),
                wire_rows(&source, other.1),
                "untouched rows of {other:?}"
            );
        }

        let overrides = node(&doc, instance).instance_overrides.clone();
        rename(&mut doc, instance, "renamed");
        let edited = export(&doc, &assets);
        let mut rows = wire_rows(&edited, local);
        let name = rows.pop().and_then(|row| row.field("name").cloned());
        assert_eq!(name, Some(KiwiValue::String("renamed".to_owned())));
        assert_eq!(rows, expected, "{instance}");
        let (back, _) = import(&edited);
        assert_eq!(node(&back, instance).name, "renamed");
        assert_eq!(node(&back, instance).instance_overrides, overrides);
    }
}

fn matrix(m02: f32, m12: f32) -> KiwiValue {
    kv_obj([
        ("m00", float(1.0)),
        ("m01", float(0.0)),
        ("m02", float(m02)),
        ("m10", float(0.0)),
        ("m11", float(1.0)),
        ("m12", float(m12)),
    ])
}

fn derived_entry(key: u32, transform: Option<KiwiValue>) -> KiwiValue {
    let glyph = kv_obj([
        ("commandsBlob", KiwiValue::Uint(0)),
        ("position", mk_sz(0.0, 12.0)),
        ("fontSize", float(16.0)),
        ("firstCharacter", KiwiValue::Uint(0)),
        ("rotation", float(0.0)),
    ]);
    let data = kv_obj([("glyphs", KiwiValue::Array(vec![glyph]))]);
    let mut fields: Extra = vec![("derivedTextData", data)];
    if let Some(transform) = transform {
        fields.push(("transform", transform));
    }
    row(&[(9, key)], fields)
}

#[test]
fn derived_symbol_data_is_keyed_by_node_guids_with_its_offset() {
    let derived = KiwiValue::Array(vec![
        derived_entry(101, Some(matrix(7.5, -3.0))),
        derived_entry(102, None),
        derived_entry(103, Some(matrix(f32::NAN, 4.0))),
    ]);
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "a", vec![]),
            text_nc(11, 10, "a.one", vec![override_key(101)]),
            text_nc(12, 10, "a.two", vec![override_key(102)]),
            text_nc(13, 10, "a.three", vec![override_key(103)]),
            layer_nc(
                40,
                1,
                "INSTANCE",
                "ia",
                vec![symbol_data(10, vec![]), ("derivedSymbolData", derived)],
            ),
        ],
        vec![vec![
            1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 128, 63, 0, 0, 0, 0, 0,
        ]],
    );
    let (doc, _) = import(&bytes);
    let texts = &doc
        .preserved
        .as_ref()
        .expect("preserved")
        .derived_symbol_text;
    assert_eq!(
        texts.keys().collect::<Vec<_>>(),
        ["1:40/1:11", "1:40/1:12", "1:40/1:13"]
    );
    assert_eq!(texts["1:40/1:11"].transform_offset, Some([7.5, -3.0]));
    assert_eq!(texts["1:40/1:12"].transform_offset, None);
    assert_eq!(texts["1:40/1:13"].transform_offset, None);
    assert_eq!(diagnostic_count(&doc, UNRESOLVED), 0);
}

fn root_clear_fig() -> Vec<u8> {
    let clear = row(&[(1, 10)], vec![("fillPaints", KiwiValue::Array(vec![]))]);
    fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "card", vec![solid(1.0)]),
            layer_nc(11, 10, "RECTANGLE", "card.body", vec![solid(0.25)]),
            instance_nc(40, "cleared", 10, vec![clear]),
            instance_nc(41, "plain", 10, vec![]),
        ],
        vec![],
    )
}

fn assert_root_clear(doc: &AkDesignDocument) {
    let cleared = node(doc, "cleared");
    let component = cleared.component_id.clone().expect("component");
    assert_eq!(
        cleared.instance_overrides,
        [ov(component.as_str(), OverrideValue::Fills(vec![]))]
    );
    assert_cleared_scene(doc);
}

fn assert_cleared_scene(doc: &AkDesignDocument) {
    let component = node(doc, "plain").component_id.clone().expect("component");
    let master = &doc.nodes[&component];
    assert!(!master.fills.is_empty());
    assert_eq!(shown(doc, "cleared", "cleared").fills, []);
    assert_eq!(shown(doc, "plain", "plain").fills, master.fills);
    for root in ["cleared", "plain"] {
        assert!(!shown(doc, root, "card.body").fills.is_empty(), "{root}");
    }
}

#[test]
fn root_fill_clear_imports_expands_and_survives_two_round_trips() {
    let source = root_clear_fig();
    let (mut doc, assets) = import(&source);
    assert_root_clear(&doc);

    let (untouched, untouched_assets) = import(&export(&doc, &assets));
    assert_root_clear(&untouched);
    assert_root_clear(&import(&export(&untouched, &untouched_assets)).0);

    rename(&mut doc, "cleared", "cleared and renamed");
    let edited = export(&doc, &assets);
    let name = KiwiValue::String("cleared and renamed".to_owned());
    let changes = vec![("fillPaints", KiwiValue::Array(vec![])), ("name", name)];
    assert_eq!(wire_rows(&edited, 40), [row(&[(1, 10)], changes)]);
    let symbol = wire_nodes(&edited)[&(1, 40)]
        .field("symbolData")
        .and_then(|sd| sd.field("symbolID"))
        .cloned();
    assert_eq!(symbol, Some(mk_guid(1, 10)));
    assert_root_clear(&import(&edited).0);
}

#[test]
fn root_fill_clear_passes_three_way_merge_with_an_unrelated_edit() {
    let (base, _) = import(&root_clear_fig());
    let mut edited = base.clone();
    rename(&mut edited, "plain", "renamed sibling");
    for (ours, theirs) in [(&edited, &base), (&base, &edited)] {
        let merged = merge_scenes(&base, ours, theirs).expect("merge");
        assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
        validate_document_invariants(&merged.document).expect("merged document is valid");
        assert_eq!(node(&merged.document, "plain").name, "renamed sibling");
        assert_root_clear(&merged.document);
    }
}

fn split_and_link(doc: &AkDesignDocument, assets: &AssetStore) -> AkDesignDocument {
    let plan = split_import(doc, assets, &AkDesignFormatter::new()).expect("split import");
    let temp = TempDir::new().expect("tempdir");
    for write in &plan.writes {
        let full = temp.path().join(&write.rel_path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(&full, &write.contents).expect("write");
    }
    let jailed = JailedFs::new(temp.path()).expect("jailed fs");
    let graph = load_project_graph(
        &jailed as &dyn WorkspaceFs,
        &AkDesignParser::new(),
        "akdesign.toml",
        ParseMode::Strict,
    )
    .expect("load project graph");
    link_project(graph).expect("link project").document
}

#[test]
fn root_fill_clear_survives_split_and_link() {
    let (doc, assets) = import(&root_clear_fig());
    let linked = split_and_link(&doc, &assets);
    let values: Vec<_> = node(&linked, "cleared")
        .instance_overrides
        .iter()
        .map(|o| o.value.clone())
        .collect();
    assert_eq!(values, [OverrideValue::Fills(vec![])]);
    assert_cleared_scene(&linked);
}

fn layer_fig() -> Vec<u8> {
    let pair = |mode: &'static str| ("stackMode", KiwiValue::enum_named(mode));
    let font = kv_obj([
        ("family", text("Inter")),
        ("style", text("Regular")),
        ("postscript", text("")),
    ]);
    let mut frame = stroked();
    frame.extend([
        pair("HORIZONTAL"),
        ("stackPadding", float(4.0)),
        ("stackSpacing", float(2.0)),
        ("stackPrimarySizing", KiwiValue::enum_named("FIXED")),
    ]);
    let slot = vec![symbol_data(50, vec![])];
    let arc = kv_obj([
        ("startingAngle", float(0.0)),
        ("endingAngle", float(1.5)),
        ("innerRadius", float(0.5)),
    ]);
    let rows = vec![
        row(
            &[(1, 11)],
            vec![
                ("strokeWeight", float(5.0)),
                ("stackVerticalPadding", float(11.0)),
                ("stackPaddingRight", float(13.0)),
                ("stackPaddingBottom", float(14.0)),
                ("stackHorizontalPadding", float(12.0)),
                ("stackSpacing", float(9.0)),
                (
                    "stackPrimarySizing",
                    KiwiValue::enum_named("RESIZE_TO_FIT_WITH_IMPLICIT_SIZE"),
                ),
                ("stackChildPrimaryGrow", float(1.0)),
            ],
        ),
        row(&[(1, 12)], vec![("fontSize", float(30.0))]),
        row(&[(1, 13)], vec![("arcData", arc)]),
        row(&[(1, 14)], vec![("strokeWeight", float(7.0))]),
    ];
    fig(
        vec![
            layer_nc(50, 1, "SYMBOL", "n", stroked()),
            layer_nc(10, 1, "SYMBOL", "m", vec![pair("VERTICAL")]),
            layer_nc(11, 10, "FRAME", "m.row", frame),
            text_nc(
                12,
                10,
                "m.label",
                vec![("fontName", font), ("fontSize", float(12.0))],
            ),
            layer_nc(13, 10, "ELLIPSE", "m.dot", vec![]),
            layer_nc(14, 10, "INSTANCE", "m.nested", slot),
            instance_nc(40, "styled", 10, rows),
            instance_nc(41, "plain", 10, vec![]),
        ],
        vec![],
    )
}

fn expected_layers() -> Vec<InstanceOverride> {
    let layer = |path: &str, value: LayerOverride| ov(path, OverrideValue::Layer(Box::new(value)));
    let weight = |w| LayerOverride {
        stroke_weight: Some(w),
        ..LayerOverride::default()
    };
    let frame = LayerOverride {
        padding: Some(LayerPaddingOverride {
            top: Some(11.0),
            right: Some(13.0),
            bottom: Some(14.0),
            left: Some(12.0),
        }),
        spacing: Some(LayerSpacingOverride {
            gap: Some(9.0),
            counter_axis: None,
        }),
        sizing: Some(LayerSizingOverride {
            horizontal: Some(SizingMode::Hug),
            vertical: Some(SizingMode::Fill),
        }),
        ..weight(5.0)
    };
    let font = LayerOverride {
        font: Some(LayerFontOverride {
            size: Some(30.0),
            ..LayerFontOverride::default()
        }),
        ..LayerOverride::default()
    };
    let arc = LayerOverride {
        arc_data: Some(EllipseArc {
            start_angle: 0.0,
            end_angle: 1.5,
            inner_radius: 0.5,
        }),
        ..LayerOverride::default()
    };
    vec![
        layer("m.row", frame),
        layer("m.label", font),
        layer("m.dot", arc),
        layer("m.nested", weight(7.0)),
    ]
}

fn assert_layer_scene(doc: &AkDesignDocument) {
    let frame = shown(doc, "styled", "m.row");
    assert_eq!(frame.strokes[0].weight, 5.0);
    let layout = frame.auto_layout.expect("layout");
    let pad = layout.padding;
    assert_eq!(
        (pad.top, pad.right, pad.bottom, pad.left),
        (11.0, 13.0, 14.0, 12.0)
    );
    assert_eq!(layout.gap, 9.0);
    assert_eq!(frame.layout_sizing_h, SizingMode::Hug);
    assert_eq!(frame.layout_sizing_v, SizingMode::Fill);
    let label = shown(doc, "styled", "m.label").text.expect("text");
    assert_eq!(label.default_style.font_size, 30.0);
    let arc = shown(doc, "styled", "m.dot").ellipse_arc.expect("arc");
    assert_eq!((arc.end_angle, arc.inner_radius), (1.5, 0.5));
    assert_eq!(shown(doc, "styled", "m.nested").strokes[0].weight, 7.0);

    assert_eq!(shown(doc, "plain", "m.row").strokes[0].weight, 1.0);
    assert_eq!(shown(doc, "plain", "m.nested").strokes[0].weight, 1.0);
}

#[test]
fn layer_rows_import_expand_and_round_trip() {
    let (mut doc, assets) = import(&layer_fig());
    assert_eq!(node(&doc, "styled").instance_overrides, expected_layers());
    assert_layer_scene(&doc);

    let (untouched, _) = import(&export(&doc, &assets));
    assert_eq!(
        node(&untouched, "styled").instance_overrides,
        expected_layers()
    );

    rename(&mut doc, "styled", "styled and renamed");
    let (edited, _) = import(&export(&doc, &assets));
    assert_eq!(
        node(&edited, "styled").instance_overrides,
        expected_layers()
    );
    assert_layer_scene(&edited);
}

/// `textData` whose lines have the given types and levels.
fn listed(characters: &str, lines: &[(&str, i32)]) -> (&'static str, KiwiValue) {
    let lines = lines.iter().map(|(line_type, level)| {
        kv_obj([
            ("lineType", KiwiValue::enum_named(*line_type)),
            ("indentationLevel", KiwiValue::Int(*level)),
        ])
    });
    let data = [
        ("characters", text(characters)),
        ("lines", KiwiValue::Array(lines.collect())),
    ];
    ("textData", kv_obj(data))
}

#[test]
fn the_list_of_an_overridden_text_round_trips_line_by_line() {
    let bullets = [("UNORDERED_LIST", 1), ("UNORDERED_LIST", 1)];
    let mixed = [("PLAIN", 0), ("ORDERED_LIST", 2), ("UNORDERED_LIST", 1)];
    let plain = [("PLAIN", 0), ("PLAIN", 0)];
    let rows = |lines: (&'static str, KiwiValue)| vec![row(&[(1, 12)], vec![lines])];
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "m", vec![]),
            layer_nc(12, 10, "TEXT", "m.label", vec![listed("a\nb", &bullets)]),
            instance_nc(40, "mixed", 10, rows(listed("c\nd\ne", &mixed))),
            instance_nc(41, "plain", 10, rows(listed("f\ng", &plain))),
        ],
        vec![],
    );
    let item = |style, level| LineList { style, level };
    let expected = |content: &str, list: Vec<LineList>| {
        let layer = LayerOverride {
            text_box: Some(LayerTextBoxOverride {
                list: Some(list),
                ..LayerTextBoxOverride::default()
            }),
            ..LayerOverride::default()
        };
        vec![
            ov("m.label", OverrideValue::Text(content.to_owned())),
            ov("m.label", OverrideValue::Layer(Box::new(layer))),
        ]
    };
    let mixed = vec![
        LineList::default(),
        item(ListStyle::Ordered, 2),
        item(ListStyle::Unordered, 1),
    ];
    let (mut doc, assets) = import(&bytes);
    let check = |doc: &AkDesignDocument| {
        let label = node(doc, "m.label").text.as_ref().expect("text");
        assert_eq!(label.list, [item(ListStyle::Unordered, 1)]);
        let overrides = |id| node(doc, id).instance_overrides.clone();
        assert_eq!(overrides("mixed"), expected("c\nd\ne", mixed.clone()));
        assert_eq!(overrides("plain"), expected("f\ng", vec![]));
        let shown = shown(doc, "mixed", "m.label").text.expect("text");
        assert_eq!(
            (shown.content.as_str(), shown.list),
            ("c\nd\ne", mixed.clone())
        );
    };
    check(&doc);
    rename(&mut doc, "mixed", "edited");
    rename(&mut doc, "plain", "edited too");
    let (edited, _) = import(&export(&doc, &assets));
    check(&edited);
}

#[test]
fn layer_rows_survive_split_and_link() {
    let (doc, assets) = import(&layer_fig());
    let linked = split_and_link(&doc, &assets);
    let values = |doc: &AkDesignDocument| -> Vec<OverrideValue> {
        let overrides = &node(doc, "styled").instance_overrides;
        overrides.iter().map(|o| o.value.clone()).collect()
    };
    assert_eq!(values(&linked), values(&doc));
    assert_layer_scene(&linked);
}

/// Binds left padding and stroke weight of the master frame to a variable of value 3.
fn bind_master(doc: &mut AkDesignDocument) {
    let mode = VariableMode {
        id: "base".to_owned(),
        name: "base".to_owned(),
    };
    let space = VariableDef {
        name: "space".to_owned(),
        var_type: VariableType::Float,
        values_by_mode: BTreeMap::from([("base".to_owned(), VariableValue::Float(3.0))]),
        ..VariableDef::default()
    };
    doc.collections.insert(
        "m".to_owned(),
        VariableCollection {
            name: "m".to_owned(),
            default_mode: "base".to_owned(),
            modes: vec![mode],
            variables: BTreeMap::from([("space".to_owned(), space)]),
        },
    );
    let frame = doc.nodes.get_mut(&NodeId::new("m.row")).expect("m.row");
    for field in ["padding_left", "stroke_weight"] {
        frame
            .variable_bindings
            .fields
            .insert(field.to_owned(), "$m.space".to_owned());
    }
}

#[test]
fn layer_beats_the_variable_bound_on_the_master() {
    let (mut doc, assets) = import(&layer_fig());
    bind_master(&mut doc);
    let (back, _) = import(&export(&doc, &assets));
    for doc in [&doc, &back] {
        assert_layer_scene_bound(doc);
    }
}

fn assert_layer_scene_bound(doc: &AkDesignDocument) {
    let frame = shown(doc, "styled", "m.row");
    assert_eq!(frame.strokes[0].weight, 5.0);
    assert_eq!(frame.auto_layout.expect("layout").padding.left, 12.0);

    let bound = |root: &str| -> [Vec<String>; 2] {
        let instances = expand_subtree(doc, &NodeId::new(root)).expect("expand");
        let (_, view) = resolve_view_bindings(doc, &instances, None).expect("view bindings");
        let (_, document) = resolve_document_bindings(doc, None).expect("document bindings");
        let occurrence = OccurrenceId::new(root).child("m.row");
        [view, document].map(|bindings| {
            let values = bindings.node_values.get(&occurrence);
            values
                .into_iter()
                .flat_map(BTreeMap::keys)
                .filter(|k| *k == "padding_left" || *k == "stroke_weight")
                .cloned()
                .collect()
        })
    };
    let none: [Vec<String>; 2] = [Vec::new(), Vec::new()];
    assert_eq!(bound("styled"), none);
    for keys in bound("plain") {
        assert_eq!(keys, ["padding_left", "stroke_weight"]);
    }
}

fn sized_fig(size: f32) -> Vec<u8> {
    let extra = vec![("size", mk_sz(size, size))];
    fig(vec![layer_nc(95, 1, "RECTANGLE", "broken", extra)], vec![])
}

fn json_nulls(json: &str) -> usize {
    [":null", "[null", ",null"]
        .iter()
        .map(|pattern| json.matches(pattern).count())
        .sum()
}

#[test]
fn nan_size_is_sanitized_serializable_and_kept_on_the_wire() {
    let (doc, assets) = import(&sized_fig(f32::NAN));
    let broken = node(&doc, "broken");
    assert_eq!((broken.width, broken.height), (0.0, 0.0));
    assert_eq!(diagnostic_count(&doc, NON_FINITE), 1);

    let (zero, _) = import(&sized_fig(0.0));
    let json = |doc: &AkDesignDocument| {
        let preserved: &PreservedFigData = doc.preserved.as_ref().expect("preserved");
        (
            serde_json::to_string(doc).expect("document json"),
            serde_json::to_string(preserved).expect("preserved json"),
        )
    };
    let (doc_json, preserved_json) = json(&doc);
    let (zero_doc_json, zero_preserved_json) = json(&zero);
    assert_eq!(json_nulls(&doc_json), json_nulls(&zero_doc_json));
    assert_eq!(
        json_nulls(&preserved_json),
        json_nulls(&zero_preserved_json)
    );
    let back: AkDesignDocument = serde_json::from_str(&doc_json).expect("document again");
    assert_eq!(node(&back, "broken"), broken);
    let preserved: PreservedFigData =
        serde_json::from_str(&preserved_json).expect("preserved again");
    assert_eq!(&preserved, &**doc.preserved.as_ref().expect("preserved"));

    let wire = wire_nodes(&export(&doc, &assets));
    let size = wire[&(1, 95)].field("size").expect("size");
    for axis in ["x", "y"] {
        let value = size.field(axis).and_then(KiwiValue::as_f32);
        assert!(value.is_some_and(f32::is_nan), "{axis}: {value:?}");
    }
}

#[test]
fn f276_engine_import_split_import_and_render_surface_import_diagnostics() {
    let bytes = fig(
        vec![
            layer_nc(10, 1, "SYMBOL", "comp", vec![]),
            text_nc(11, 10, "comp.label", vec![]),
            instance_nc(12, "inst", 10, vec![text_row(&[(1, 999)], "Missing")]),
            layer_nc(
                13,
                10,
                "RECTANGLE",
                "bad",
                vec![("size", mk_sz(f32::NAN, 10.0))],
            ),
        ],
        vec![],
    );
    let has_codes = |diags: &[akort_design::ir::CapabilityDiagnostic]| {
        let codes: Vec<&str> = diags.iter().map(|d| d.code.as_str()).collect();
        assert!(
            codes.contains(&UNRESOLVED),
            "missing {UNRESOLVED}: {diags:?}"
        );
        assert!(
            codes.contains(&NON_FINITE),
            "missing {NON_FINITE}: {diags:?}"
        );
    };

    let tmp_import = TempDir::new().expect("temp import dir");
    std::fs::write(tmp_import.path().join("in.fig"), &bytes).expect("write fig");
    let engine = DesignEngine::new(tmp_import.path()).expect("open engine");
    let report = engine.import("in.fig", "imported").expect("import fig");
    has_codes(&report.diagnostics);
    let json = serde_json::to_string(&report).expect("serialize commit report");
    assert!(json.contains(UNRESOLVED), "{json}");
    assert!(json.contains(NON_FINITE), "{json}");

    let rendered = engine
        .render_direct(
            "in.fig",
            Some("inst"),
            &RenderRequest {
                backend: RenderBackend::Cpu,
                ..RenderRequest::default()
            },
        )
        .expect("render fig");
    has_codes(&rendered.output.diagnostics);

    let svg = engine
        .export_svg("in.fig", Some("inst"), None, None)
        .expect("export svg");
    has_codes(&svg.diagnostics);

    let tmp_split = TempDir::new().expect("temp split dir");
    std::fs::write(tmp_split.path().join("in.fig"), &bytes).expect("write fig");
    let split_engine = DesignEngine::new(tmp_split.path()).expect("open split engine");
    let split_report = split_engine.split_import("in.fig").expect("split import");
    has_codes(&split_report.diagnostics);
}
