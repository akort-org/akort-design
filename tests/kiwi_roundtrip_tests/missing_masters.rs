//! Instances whose master is absent (lane p0-d).
use akort_design::engine::{DesignEngine, RenderRequest, RenderResult};
use akort_design::error::DesignResult;
use akort_design::ir::{CapabilityDiagnostic, NodeId, OverrideValue};
use akort_design::kiwi::{KiwiFigCompiler, KiwiValue};
use akort_design::raster::RenderBackend;
use akort_design::traits::FigCompiler;
use tempfile::TempDir;

use crate::preserved_roundtrip::{encode_test_fig, kv_obj, mk_guid, mk_nc, mk_pi, mk_sz};

type Extra = Vec<(&'static str, KiwiValue)>;

const MASTER: &str = "MissingComponentMaster";
const SWAP: &str = "MissingSwapTarget";
const ABSENT: u32 = 999;
const RED: [f32; 3] = [1.0, 0.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];

fn fill(rgb: [f32; 3]) -> (&'static str, KiwiValue) {
    let [r, g, b] = rgb.map(KiwiValue::Float);
    let color = kv_obj([("r", r), ("g", g), ("b", b), ("a", KiwiValue::Float(1.0))]);
    let paint = kv_obj([
        ("type", KiwiValue::enum_named("SOLID")),
        ("color", color),
        ("opacity", KiwiValue::Float(1.0)),
        ("visible", KiwiValue::Bool(true)),
    ]);
    ("fillPaints", KiwiValue::Array(vec![paint]))
}

fn layer(local: u32, parent: u32, ty: &str, extra: Extra) -> KiwiValue {
    let mut fields: Extra = vec![
        ("parentIndex", mk_pi(1, parent, &format!("{local:06}"))),
        ("size", mk_sz(40.0, 20.0)),
    ];
    fields.extend(extra);
    mk_nc(1, local, ty, &format!("Layer {local}"), fields)
}

fn instance(local: u32, parent: u32, symbol: u32, rows: Vec<KiwiValue>, extra: Extra) -> KiwiValue {
    let data = kv_obj([
        ("symbolID", mk_guid(1, symbol)),
        ("symbolOverrides", KiwiValue::Array(rows)),
    ]);
    let mut fields: Extra = vec![("symbolData", data)];
    fields.extend(extra);
    layer(local, parent, "INSTANCE", fields)
}

fn fig(layers: Vec<KiwiValue>) -> Vec<u8> {
    let page = vec![("parentIndex", mk_pi(0, 0, "!"))];
    let mut ncs = vec![
        mk_nc(0, 0, "DOCUMENT", "Document", vec![]),
        mk_nc(1, 1, "CANVAS", "Page 1", page),
    ];
    ncs.extend(layers);
    encode_test_fig(ncs, vec![])
}

fn render(fig: &[u8], node: &str) -> DesignResult<RenderResult> {
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), fig).expect("write fig");
    let request = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    DesignEngine::new(dir.path())
        .expect("open engine")
        .render_direct("in.fig", Some(node), &request)
}

fn found<'a>(result: &'a RenderResult, code: &str) -> Vec<&'a CapabilityDiagnostic> {
    let all = result.output.diagnostics.iter();
    all.filter(|d| d.code == code).collect()
}

fn center(result: &RenderResult) -> [u8; 4] {
    let image = &result.output.image;
    let at = ((image.height / 2 * image.width + image.width / 2) * 4) as usize;
    let pixel = &image.pixels[at..at + 4];
    pixel.try_into().expect("four channels")
}

/// Outer master 10 holds instance 11 of the blue master 20; instance 30 shows master 10.
fn nested(rows: Vec<KiwiValue>, extra: Extra, slot: Extra) -> Vec<u8> {
    fig(vec![
        layer(20, 1, "SYMBOL", vec![]),
        layer(21, 20, "RECTANGLE", vec![fill(BLUE)]),
        layer(10, 1, "SYMBOL", vec![]),
        instance(11, 10, 20, vec![], slot),
        instance(30, 1, 10, rows, extra),
    ])
}

#[test]
fn instance_of_an_absent_master_renders_as_a_plain_container() {
    let bytes = fig(vec![
        layer(11, 1, "FRAME", vec![]),
        instance(12, 11, ABSENT, vec![], vec![fill(RED)]),
        instance(13, 11, ABSENT, vec![], vec![]),
    ]);
    let result = render(&bytes, "1:12").expect("render without the master");
    assert_eq!(center(&result), [255, 0, 0, 255]);

    let diagnostics = found(&result, MASTER);
    assert_eq!(diagnostics.len(), 1, "one aggregated entry per code");
    assert_eq!(diagnostics[0].node_id.as_deref(), Some("1:12"));
    let message = &diagnostics[0].message;
    assert!(message.contains("2 occurrences"), "{message}");
    assert!(found(&result, SWAP).is_empty());
}

#[test]
fn override_row_swapping_to_an_absent_component_is_dropped() {
    let path = kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 11)]))]);
    let row = kv_obj([
        ("guidPath", path),
        ("overriddenSymbolID", mk_guid(1, ABSENT)),
    ]);
    let result = render(&nested(vec![row], vec![], vec![]), "1:30").expect("render without swap");
    assert_eq!(center(&result), [0, 0, 255, 255]);

    let diagnostics = found(&result, SWAP);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].node_id.as_deref(), Some("1:30"));
    assert!(found(&result, MASTER).is_empty());
}

#[test]
fn property_swapping_to_an_absent_component_is_dropped() {
    let slot = kv_obj([
        ("defID", mk_guid(1, 100)),
        (
            "componentPropNodeField",
            KiwiValue::enum_named("OVERRIDDEN_SYMBOL_ID"),
        ),
    ]);
    let assignment = kv_obj([
        ("defID", mk_guid(1, 100)),
        ("value", kv_obj([("guidValue", mk_guid(1, ABSENT))])),
    ]);
    let bytes = nested(
        vec![],
        vec![(
            "componentPropAssignments",
            KiwiValue::Array(vec![assignment]),
        )],
        vec![("componentPropRefs", KiwiValue::Array(vec![slot]))],
    );
    let result = render(&bytes, "1:30").expect("render without swap");
    assert_eq!(center(&result), [0, 0, 255, 255]);
    let diagnostics = found(&result, SWAP);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].node_id.as_deref(), Some("1:30"));
}

#[test]
fn editable_import_keeps_references_to_absent_components() {
    let path = kv_obj([("guids", KiwiValue::Array(vec![mk_guid(1, 11)]))]);
    let row = kv_obj([
        ("guidPath", path),
        ("overriddenSymbolID", mk_guid(1, ABSENT)),
    ]);
    let bytes = nested(vec![row], vec![], vec![]);
    let (doc, _) = KiwiFigCompiler.import_fig(&bytes).expect("import swap");
    let raw = NodeId::new(format!("1:{ABSENT}"));
    let overrides = &doc.nodes[&NodeId::new("1:30")].instance_overrides;
    assert_eq!(
        overrides[0].value,
        OverrideValue::ComponentSwap(raw.clone())
    );

    let bytes = fig(vec![instance(12, 1, ABSENT, vec![], vec![])]);
    let (doc, _) = KiwiFigCompiler.import_fig(&bytes).expect("import instance");
    assert_eq!(doc.nodes[&NodeId::new("1:12")].component_id, Some(raw));
    let entries = doc
        .preserved
        .as_ref()
        .expect("preserved")
        .import_diagnostics();
    assert!(!entries.entries().contains_key(MASTER));
}
