use std::collections::BTreeMap;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, CompactWireStore, DerivedTextData, DerivedTextGlyph, DocumentColorProfile,
    InstanceOverride, NodeId, NodeKind, OverrideValue, PreservedFigData, RawWireField, VectorData,
    WireGuid,
};
use akort_design::kiwi::{
    KiwiSchema, KiwiValue, WireMessageSplicer, decode_message_exact_with_limits,
    encode_binary_schema, encode_field_with_budget, encode_message_with_budget,
    try_default_fig_schema,
};
use akort_design::limits::{DesignLimits, RequestMemoryBudget};
use akort_design::vcs::{
    MergeResult, merge_scenes, merge_scenes_with_budget_and_limits, validate_document_invariants,
};

use crate::common::{make_node, plugin_rec, raw_blob, sample_base_document};

pub(crate) fn wg(session_id: u32, local_id: u32) -> WireGuid {
    WireGuid::new(session_id, local_id)
}

fn kv_obj<const N: usize>(entries: [(&str, KiwiValue); N]) -> KiwiValue {
    KiwiValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

pub(crate) fn kv_nc(
    guid: (u32, u32),
    phase: &str,
    kind: &str,
    name: &str,
    parent: (u32, u32),
) -> KiwiValue {
    let g = |s, l| {
        kv_obj([
            ("sessionID", KiwiValue::Uint(s)),
            ("localID", KiwiValue::Uint(l)),
        ])
    };
    kv_obj([
        ("guid", g(guid.0, guid.1)),
        ("phase", KiwiValue::enum_named(phase)),
        ("type", KiwiValue::enum_named(kind)),
        ("name", KiwiValue::String(name.to_owned())),
        (
            "parentIndex",
            kv_obj([
                ("guid", g(parent.0, parent.1)),
                ("position", KiwiValue::String("a0".to_owned())),
            ]),
        ),
    ])
}

pub(crate) fn kv_frame(guid: (u32, u32), name: &str, parent: (u32, u32)) -> KiwiValue {
    kv_nc(guid, "CREATED", "FRAME", name, parent)
}

pub(crate) fn build_wire_store(schema: &KiwiSchema, ncs: &[KiwiValue]) -> CompactWireStore {
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let mut splicer = WireMessageSplicer::new(&budget).expect("splicer");
    for nc in ncs {
        splicer.push_node_change_value(schema, nc).expect("push nc");
    }
    splicer
        .finish_compact_store(schema, &limits)
        .expect("finish")
        .0
}

fn raw_vector_data_field(schema: &KiwiSchema, blob_idx: u32) -> RawWireField {
    let budget = RequestMemoryBudget::default();
    let field = schema
        .field_of("NodeChange", "vectorData")
        .expect("vectorData");
    let (kiwi_bytes, res) = encode_field_with_budget(
        schema,
        field,
        &kv_obj([("vectorNetworkBlob", KiwiValue::Uint(blob_idx))]),
        &budget,
    )
    .expect("encode vectorData");
    drop(res);
    RawWireField { kiwi_bytes }
}

fn make_derived_text_data(schema: &KiwiSchema, commands_blob: u32) -> DerivedTextData {
    let budget = RequestMemoryBudget::default();
    let dt_val = kv_obj([(
        "glyphs",
        KiwiValue::Array(vec![kv_obj([(
            "commandsBlob",
            KiwiValue::Uint(commands_blob),
        )])]),
    )]);
    let (raw_kiwi_bytes, res) =
        encode_message_with_budget(schema, "DerivedTextData", &dt_val, &budget)
            .expect("encode DerivedTextData");
    drop(res);
    DerivedTextData {
        glyphs: vec![DerivedTextGlyph {
            commands_blob,
            ..Default::default()
        }],
        glyph_blobs: vec![commands_blob],
        raw_kiwi_bytes,
        truncation_start_index: None,
        is_blank_layout: false,
        ..DerivedTextData::default()
    }
}

fn base_with_extra_blob(version: u32, sha: &str, b64: &str) -> AkDesignDocument {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: encode_binary_schema(
                try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
            )
            .expect("encode schema"),
            container_version: version,
            color_profile: DocumentColorProfile::Srgb,
            extra_blobs: BTreeMap::from([(0, raw_blob(0, sha, b64))]),
            ..PreservedFigData::default()
        }
        .into(),
    );
    base
}

fn add_vector_child(
    doc: &mut AkDesignDocument,
    id: &str,
    src_id: &str,
    name: &str,
    order_key: &str,
    guid: Option<WireGuid>,
    vector: VectorData,
) {
    let mut node = make_node(
        id,
        Some(src_id),
        NodeKind::Vector,
        name,
        Some("body"),
        48.0,
        48.0,
    );
    node.order_key = order_key.to_owned();
    node.wire_guid = guid;
    node.vector = Some(vector);
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(node.id.clone());
    doc.nodes.insert(node.id.clone(), node);
}

fn extra_sha(preserved: &PreservedFigData, idx: u32) -> Option<&str> {
    preserved.extra_blobs.get(&idx).map(|b| b.sha256.as_str())
}

pub(crate) fn has_conflict(merged: &MergeResult, node_id: &str, property: &str) -> bool {
    merged
        .conflicts
        .iter()
        .any(|c| c.node_id == node_id && c.property == property)
}

#[test]
fn merge_two_sided_preserves_fig_data_envelope() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let schema_blob = encode_binary_schema(schema).expect("encode schema");
    let nc_dash = kv_frame((1, 1), "Dashboard", (0, 1));
    let nc_header = kv_frame((1, 2), "Header", (1, 1));
    let nc_body = kv_frame((1, 3), "Body", (1, 1));
    let nc_title = kv_nc((1, 4), "CREATED", "TEXT", "Title", (1, 2));

    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: schema_blob.clone(),
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            wire_store: build_wire_store(schema, &[nc_dash.clone(), nc_title.clone()]),
            extra_blobs: BTreeMap::from([(0, raw_blob(0, "sha-base-blob", "AQID"))]),
            asset_wire_to_sha256: BTreeMap::from([("wire-base".into(), "sha-asset-base".into())]),
            preserved_videos: BTreeMap::from([("video-base".into(), "sha-video-base".into())]),
            plugin_data: BTreeMap::from([
                (wg(1, 1), vec![plugin_rec("akort", "base_key", "base_val")]),
                (
                    wg(1, 4),
                    vec![
                        plugin_rec("akort", "tag", "first"),
                        plugin_rec("akort", "tag", "second"),
                    ],
                ),
            ]),
            shared_plugin_data: BTreeMap::from([(
                wg(1, 1),
                BTreeMap::from([(
                    "ns.base".into(),
                    BTreeMap::from([("k0".into(), "v0".into())]),
                )]),
            )]),
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), wg(0, 1)),
                (NodeId::new("dashboard"), wg(1, 1)),
                (NodeId::new("header"), wg(1, 2)),
                (NodeId::new("body"), wg(1, 3)),
                (NodeId::new("title"), wg(1, 4)),
            ]),
            baseline_node_digests: BTreeMap::from([(
                NodeId::new("dashboard"),
                "digest-dash".into(),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let add_side = |doc: &mut AkDesignDocument,
                    blob_idx: u32,
                    tag: &str,
                    b64: &str,
                    guid: WireGuid,
                    ns_k: &str,
                    ns_v: &str,
                    extra_nc: KiwiValue| {
        let p = doc.preserved.as_mut().expect("preserved");
        p.extra_blobs.insert(
            blob_idx,
            raw_blob(blob_idx, &format!("sha-{tag}-blob"), b64),
        );
        p.asset_wire_to_sha256
            .insert(format!("wire-{tag}"), format!("sha-asset-{tag}"));
        p.preserved_videos
            .insert(format!("video-{tag}"), format!("sha-video-{tag}"));
        p.plugin_data.entry(wg(1, 1)).or_default().push(plugin_rec(
            "akort",
            &format!("{tag}_shared_key"),
            &format!("{tag}_shared_val"),
        ));
        p.plugin_data.insert(
            guid,
            vec![plugin_rec(
                "akort",
                &format!("{tag}_key"),
                &format!("{tag}_val"),
            )],
        );
        p.shared_plugin_data.entry(wg(1, 1)).or_default().insert(
            format!("ns.{tag}"),
            BTreeMap::from([(ns_k.into(), ns_v.into())]),
        );
        p.wire_store = build_wire_store(schema, &[nc_dash.clone(), nc_title.clone(), extra_nc]);
    };

    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 1280.0;
    add_side(
        &mut ours,
        1,
        "ours",
        "BAUG",
        wg(1, 2),
        "k1",
        "v1",
        nc_header,
    );

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .name = "Main Content".to_owned();
    add_side(
        &mut theirs,
        2,
        "theirs",
        "BwgJ",
        wg(1, 3),
        "k2",
        "v2",
        nc_body,
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("two-sided merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc must satisfy invariants");

    let p = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    fn get_str<'a>(m: &'a BTreeMap<String, String>, k: &str) -> Option<&'a str> {
        m.get(k).map(String::as_str)
    }
    assert_eq!(p.schema_blob, schema_blob);
    assert_eq!(p.container_version, 21);
    assert!(p.has_blob(0) && p.has_blob(1) && p.has_blob(2));
    assert_eq!(
        get_str(&p.asset_wire_to_sha256, "wire-base"),
        Some("sha-asset-base")
    );
    assert_eq!(
        get_str(&p.asset_wire_to_sha256, "wire-ours"),
        Some("sha-asset-ours")
    );
    assert_eq!(
        get_str(&p.asset_wire_to_sha256, "wire-theirs"),
        Some("sha-asset-theirs")
    );
    assert_eq!(
        get_str(&p.preserved_videos, "video-base"),
        Some("sha-video-base")
    );
    assert_eq!(
        get_str(&p.preserved_videos, "video-ours"),
        Some("sha-video-ours")
    );
    assert_eq!(
        get_str(&p.preserved_videos, "video-theirs"),
        Some("sha-video-theirs")
    );

    let dash_plugins = p.plugin_data.get(&wg(1, 1)).expect("dashboard plugin_data");
    assert!(
        dash_plugins
            .iter()
            .any(|r| r.key == "base_key" && r.value == "base_val")
    );
    assert!(
        dash_plugins
            .iter()
            .any(|r| r.key == "ours_shared_key" && r.value == "ours_shared_val")
    );
    assert!(
        dash_plugins
            .iter()
            .any(|r| r.key == "theirs_shared_key" && r.value == "theirs_shared_val")
    );
    assert!(p.plugin_data.contains_key(&wg(1, 2)) && p.plugin_data.contains_key(&wg(1, 3)));
    let shared_ns = p
        .shared_plugin_data
        .get(&wg(1, 1))
        .expect("shared_plugin_data");
    assert!(
        shared_ns.contains_key("ns.base")
            && shared_ns.contains_key("ns.ours")
            && shared_ns.contains_key("ns.theirs")
    );
    // Untouched identical plugin_data with repeated keys must be preserved verbatim.
    let title_plugins = p.plugin_data.get(&wg(1, 4)).expect("title plugin_data");
    assert_eq!(title_plugins.len(), 2);
    assert_eq!(
        (
            title_plugins[0].value.as_str(),
            title_plugins[1].value.as_str()
        ),
        ("first", "second")
    );

    // Stale wire slice on 1:1 must be dropped after two-sided sidecar merge; untouched/single-sided stay.
    assert!(!p.has_wire_node(wg(1, 1)));
    assert!(p.has_wire_node(wg(1, 2)) && p.has_wire_node(wg(1, 3)) && p.has_wire_node(wg(1, 4)));
    assert_eq!(
        p.source_to_wire.get(&NodeId::new("page-1")),
        Some(&wg(0, 1))
    );
    assert_eq!(
        p.baseline_node_digests
            .get(&NodeId::new("dashboard"))
            .map(String::as_str),
        Some("digest-dash")
    );
}

#[test]
fn merge_reconciles_colliding_blob_indices_across_branches() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let base = base_with_extra_blob(21, "sha-base-0", "AAAA");

    let mut ours = base.clone();
    add_vector_child(
        &mut ours,
        "vec-ours",
        "dashboard.vec-ours",
        "Ours Vector",
        "a0",
        None,
        VectorData {
            network_blob_index: Some(1),
            fill_geometry_blobs: vec![1],
            ..VectorData::default()
        },
    );
    ours.preserved
        .as_mut()
        .expect("ours")
        .extra_blobs
        .insert(1, raw_blob(1, "sha-ours-blob-1", "T1VSUw=="));

    let mut theirs = base.clone();
    add_vector_child(
        &mut theirs,
        "vec-theirs",
        "dashboard.vec-theirs",
        "Theirs Vector",
        "a1",
        Some(wg(1, 77)),
        VectorData {
            network_blob_index: Some(1),
            fill_geometry_blobs: vec![1],
            stroke_geometry_blobs: vec![1],
            ..VectorData::default()
        },
    );
    let theirs_p = theirs.preserved.as_mut().expect("theirs");
    theirs_p
        .extra_blobs
        .insert(1, raw_blob(1, "sha-theirs-blob-1", "VEhFSVJT"));
    theirs_p
        .derived_text
        .insert(wg(1, 77), make_derived_text_data(schema, 1));

    let merged = merge_scenes(&base, &ours, &theirs).expect("blob collision merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(extra_sha(preserved, 1), Some("sha-ours-blob-1"));
    let vec_data = merged.document.nodes[&NodeId::new("vec-theirs")]
        .vector
        .as_ref()
        .expect("vec-theirs vector");
    let remapped = vec_data
        .network_blob_index
        .expect("remapped network_blob_index");
    assert_ne!(remapped, 1);
    assert_eq!(extra_sha(preserved, remapped), Some("sha-theirs-blob-1"));
    assert_eq!(vec_data.fill_geometry_blobs, vec![remapped]);
    assert_eq!(vec_data.stroke_geometry_blobs, vec![remapped]);

    let dt = preserved
        .derived_text
        .get(&wg(1, 77))
        .expect("theirs derived_text");
    assert_eq!(dt.glyph_blobs, vec![remapped]);
    assert_eq!(dt.glyphs[0].commands_blob, remapped);
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let (dec_dt, _res) = decode_message_exact_with_limits(
        schema,
        "DerivedTextData",
        &dt.raw_kiwi_bytes,
        &budget,
        &limits,
    )
    .expect("decode remapped derived_text");
    assert_eq!(
        dec_dt
            .field("glyphs")
            .and_then(KiwiValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(|g| g.field("commandsBlob"))
            .and_then(KiwiValue::as_u32),
        Some(remapped)
    );
}

#[test]
fn merge_same_vector_colliding_blob_index_emits_conflict_and_preserves_both_blobs() {
    let schema = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
    let mut base = base_with_extra_blob(21, "sha-base-0", "AAAA");
    add_vector_child(
        &mut base,
        "shared-vec",
        "dashboard.shared-vec",
        "Shared Vector",
        "a0",
        Some(wg(1, 88)),
        VectorData {
            network_blob_index: Some(0),
            ..VectorData::default()
        },
    );
    base.preserved
        .as_mut()
        .expect("base")
        .source_to_wire
        .insert(NodeId::new("shared-vec"), wg(1, 88));

    let ours_raw_vd = raw_vector_data_field(schema, 1);
    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("shared-vec"))
        .expect("shared-vec")
        .vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    let ours_p = ours.preserved.as_mut().expect("ours");
    ours_p
        .extra_blobs
        .insert(1, raw_blob(1, "sha-ours-1", "T1VSUw=="));
    ours_p.node_unmodeled_fields.insert(
        wg(1, 88),
        BTreeMap::from([("vectorData".to_owned(), ours_raw_vd.clone())]),
    );

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("shared-vec"))
        .expect("shared-vec")
        .vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    theirs
        .preserved
        .as_mut()
        .expect("theirs")
        .extra_blobs
        .insert(1, raw_blob(1, "sha-theirs-1", "VEhFSVJT"));

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge returns conflict + both blobs");
    validate_document_invariants(&merged.document).expect("merged doc valid");
    assert!(has_conflict(
        &merged,
        "source:dashboard.shared-vec",
        "vector"
    ));
    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(extra_sha(preserved, 1), Some("sha-ours-1"));
    assert_eq!(extra_sha(preserved, 2), Some("sha-theirs-1"));
    // Ours-only unmodeled field must stay at blob 1, never rewritten to theirs's remapped blob 2.
    assert_eq!(
        preserved
            .node_unmodeled_fields
            .get(&wg(1, 88))
            .and_then(|m| m.get("vectorData")),
        Some(&ours_raw_vd)
    );
}

#[test]
fn merge_incompatible_container_version_retains_premerged_blobs() {
    let base = base_with_extra_blob(20, "sha-base-0", "QkFTRTA=");

    let mut ours = base.clone();
    add_vector_child(
        &mut ours,
        "vec-ours",
        "dashboard.vec-ours",
        "Ours Vector",
        "a0",
        None,
        VectorData {
            network_blob_index: Some(1),
            ..VectorData::default()
        },
    );
    let ours_p = ours.preserved.as_mut().expect("ours");
    ours_p.container_version = 21;
    ours_p
        .extra_blobs
        .insert(1, raw_blob(1, "sha-ours-1", "T1VSUzE="));

    let mut theirs = base.clone();
    add_vector_child(
        &mut theirs,
        "vec-theirs",
        "dashboard.vec-theirs",
        "Theirs Vector",
        "a1",
        None,
        VectorData {
            network_blob_index: Some(1),
            ..VectorData::default()
        },
    );
    let theirs_p = theirs.preserved.as_mut().expect("theirs");
    theirs_p.container_version = 22;
    theirs_p
        .extra_blobs
        .insert(1, raw_blob(1, "sha-theirs-1", "VEhFSVJTMQ=="));

    let merged = merge_scenes(&base, &ours, &theirs)
        .expect("incompatible container_version must still retain premerged blobs");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(preserved.container_version, 21);
    assert_eq!(extra_sha(preserved, 1), Some("sha-ours-1"));
    let remapped = merged.document.nodes[&NodeId::new("vec-theirs")]
        .vector
        .as_ref()
        .and_then(|v| v.network_blob_index)
        .expect("theirs vector retains remapped blob index");
    assert_ne!(remapped, 1);
    assert_eq!(extra_sha(preserved, remapped), Some("sha-theirs-1"));

    let mut theirs_missing = theirs.clone();
    theirs_missing
        .nodes
        .get_mut(&NodeId::new("vec-theirs"))
        .expect("vec-theirs")
        .vector = Some(VectorData {
        network_blob_index: Some(99),
        ..VectorData::default()
    });
    let merged_missing = merge_scenes(&base, &ours, &theirs_missing)
        .expect("missing blob produces conflict instead of silent dangling ref");
    assert!(has_conflict(&merged_missing, "blob:99", "existence"));
}

fn prop_swap_fixture() -> AkDesignDocument {
    let mut doc = sample_base_document();

    let mut comp_icon_a = make_node(
        "comp-icon-a",
        Some("components.icon-a"),
        NodeKind::Component,
        "IconA",
        None,
        24.0,
        24.0,
    );
    comp_icon_a.order_key = "b0".to_owned();
    comp_icon_a.children = vec![NodeId::new("icon-a-vec")];
    let mut icon_a_vec = make_node(
        "icon-a-vec",
        Some("components.icon-a.vec"),
        NodeKind::Vector,
        "IconAVec",
        Some("comp-icon-a"),
        24.0,
        24.0,
    );
    icon_a_vec.order_key = "a0".to_owned();

    let mut comp_icon_b = make_node(
        "comp-icon-b",
        Some("components.icon-b"),
        NodeKind::Component,
        "IconB",
        None,
        24.0,
        24.0,
    );
    comp_icon_b.order_key = "b1".to_owned();
    comp_icon_b.children = vec![NodeId::new("icon-b-badge")];
    let mut icon_b_badge = make_node(
        "icon-b-badge",
        Some("components.icon-b.badge"),
        NodeKind::Text,
        "IconBBadge",
        Some("comp-icon-b"),
        20.0,
        16.0,
    );
    icon_b_badge.order_key = "a0".to_owned();

    let mut comp_inner = make_node(
        "comp-inner",
        Some("components.inner"),
        NodeKind::Component,
        "Inner",
        None,
        64.0,
        32.0,
    );
    comp_inner.order_key = "b2".to_owned();
    comp_inner.children = vec![NodeId::new("inner-slot")];
    let mut inner_slot = make_node(
        "inner-slot",
        Some("components.inner.slot"),
        NodeKind::Instance,
        "InnerSlot",
        Some("comp-inner"),
        24.0,
        24.0,
    );
    inner_slot.order_key = "a0".to_owned();
    inner_slot.component_id = Some(NodeId::new("comp-icon-a"));
    inner_slot
        .component_prop_refs
        .insert("OVERRIDDEN_SYMBOL_ID".to_owned(), "icon_swap".to_owned());

    let mut comp_card = make_node(
        "comp-card",
        Some("components.card"),
        NodeKind::Component,
        "Card",
        None,
        240.0,
        80.0,
    );
    comp_card.order_key = "b3".to_owned();
    comp_card.children = vec![NodeId::new("card-wrap"), NodeId::new("inner-inst")];

    let mut card_wrap = make_node(
        "card-wrap",
        Some("components.card.wrap"),
        NodeKind::Frame,
        "CardWrap",
        Some("comp-card"),
        120.0,
        40.0,
    );
    card_wrap.order_key = "a0".to_owned();
    card_wrap.children = vec![NodeId::new("icon-slot")];

    let mut icon_slot = make_node(
        "icon-slot",
        Some("components.card.icon-slot"),
        NodeKind::Instance,
        "IconSlot",
        Some("card-wrap"),
        24.0,
        24.0,
    );
    icon_slot.order_key = "a0".to_owned();
    icon_slot.component_id = Some(NodeId::new("comp-icon-a"));
    icon_slot
        .component_prop_refs
        .insert("OVERRIDDEN_SYMBOL_ID".to_owned(), "icon_swap".to_owned());

    let mut inner_inst = make_node(
        "inner-inst",
        Some("components.card.inner-inst"),
        NodeKind::Instance,
        "InnerInst",
        Some("comp-card"),
        64.0,
        32.0,
    );
    inner_inst.order_key = "a1".to_owned();
    inner_inst.component_id = Some(NodeId::new("comp-inner"));

    let mut card_inst = make_node(
        "card-inst",
        Some("dashboard.body.card-inst"),
        NodeKind::Instance,
        "CardInst",
        Some("body"),
        240.0,
        80.0,
    );
    card_inst.order_key = "a0".to_owned();
    card_inst.component_id = Some(NodeId::new("comp-card"));
    card_inst.instance_overrides = vec![
        InstanceOverride {
            target_path: "@prop:icon_swap".to_owned(),
            value: OverrideValue::ComponentSwap(NodeId::new("comp-icon-b")),
        },
        InstanceOverride {
            target_path: "card-wrap/icon-slot/icon-b-badge".to_owned(),
            value: OverrideValue::Text("Swapped".to_owned()),
        },
    ];

    doc.pages[0].root_children.extend([
        comp_icon_a.id.clone(),
        comp_icon_b.id.clone(),
        comp_inner.id.clone(),
        comp_card.id.clone(),
    ]);
    doc.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(card_inst.id.clone());
    for node in [
        comp_icon_a,
        icon_a_vec,
        comp_icon_b,
        icon_b_badge,
        comp_inner,
        inner_slot,
        comp_card,
        card_wrap,
        icon_slot,
        inner_inst,
        card_inst,
    ] {
        doc.nodes.insert(node.id.clone(), node);
    }
    doc
}

#[test]
fn merge_prop_component_swap_honors_descendant_overrides_scoping_and_precedence() {
    fn card_overrides_mut(doc: &mut AkDesignDocument) -> &mut Vec<InstanceOverride> {
        &mut doc
            .nodes
            .get_mut(&NodeId::new("card-inst"))
            .expect("card-inst")
            .instance_overrides
    }

    let base = prop_swap_fixture();
    for target_path in ["card-wrap/icon-slot/icon-b-badge", "icon-slot/icon-b-badge"] {
        let mut doc = base.clone();
        card_overrides_mut(&mut doc)[1].target_path = target_path.to_owned();
        validate_document_invariants(&doc)
            .expect("@prop OVERRIDDEN_SYMBOL_ID swap must validate replacement child override");

        let mut ours = doc.clone();
        ours.nodes
            .get_mut(&NodeId::new("header"))
            .expect("header")
            .width = 1280.0;
        let mut theirs = doc.clone();
        card_overrides_mut(&mut theirs)[1].value = OverrideValue::Text("MergedSwapped".to_owned());

        let merged = merge_scenes_with_budget_and_limits(
            &doc,
            &ours,
            &theirs,
            &RequestMemoryBudget::default(),
            &DesignLimits::default(),
        )
        .expect("merge with @prop ComponentSwap and replacement-child override must succeed");
        assert!(merged.conflicts.is_empty());
        validate_document_invariants(&merged.document).expect("merged doc must satisfy invariants");
        assert_eq!(
            merged.document.nodes[&NodeId::new("card-inst")].instance_overrides[1].value,
            OverrideValue::Text("MergedSwapped".to_owned())
        );
    }

    for invalid_path in [
        "card-wrap/icon-slot/icon-a-vec",
        "icon-slot/icon-a-vec",
        "card-wrap/icon-slot/nonexistent",
        "icon-slot/nonexistent",
    ] {
        let mut invalid = base.clone();
        card_overrides_mut(&mut invalid)[1].target_path = invalid_path.to_owned();
        assert!(
            matches!(
                validate_document_invariants(&invalid),
                Err(DesignError::Validation(_))
            ),
            "invalid replacement child target `{invalid_path}` must be rejected"
        );
    }

    // Outer @prop swap must not leak across a nested instance boundary unless re-targeted.
    let mut leaked = base.clone();
    card_overrides_mut(&mut leaked).push(InstanceOverride {
        target_path: "inner-inst/inner-slot/icon-b-badge".to_owned(),
        value: OverrideValue::Text("ShouldNotLeak".to_owned()),
    });
    assert!(
        matches!(
            validate_document_invariants(&leaked),
            Err(DesignError::Validation(_))
        ),
        "outer @prop swap must not leak into nested instance subtree"
    );

    card_overrides_mut(&mut leaked).insert(
        1,
        InstanceOverride {
            target_path: "inner-inst/@prop:icon_swap".to_owned(),
            value: OverrideValue::ComponentSwap(NodeId::new("comp-icon-b")),
        },
    );
    validate_document_invariants(&leaked)
        .expect("re-targeted nested @prop swap must validate child inside nested replacement");

    // Precedence: later swap in override slice wins between direct path and @prop.
    for target_path in ["card-wrap/icon-slot/icon-b-badge", "icon-slot/icon-b-badge"] {
        let mut direct_wins = base.clone();
        *card_overrides_mut(&mut direct_wins) = vec![
            InstanceOverride {
                target_path: "@prop:icon_swap".to_owned(),
                value: OverrideValue::ComponentSwap(NodeId::new("comp-icon-b")),
            },
            InstanceOverride {
                target_path: "card-wrap/icon-slot".to_owned(),
                value: OverrideValue::ComponentSwap(NodeId::new("comp-icon-a")),
            },
            InstanceOverride {
                target_path: target_path.to_owned(),
                value: OverrideValue::Text("StaleTarget".to_owned()),
            },
        ];
        assert!(
            matches!(
                validate_document_invariants(&direct_wins),
                Err(DesignError::Validation(_))
            ),
            "later direct swap to IconA must override earlier @prop swap for `{target_path}`"
        );

        let mut prop_wins = base.clone();
        *card_overrides_mut(&mut prop_wins) = vec![
            InstanceOverride {
                target_path: "card-wrap/icon-slot".to_owned(),
                value: OverrideValue::ComponentSwap(NodeId::new("comp-icon-a")),
            },
            InstanceOverride {
                target_path: "@prop:icon_swap".to_owned(),
                value: OverrideValue::ComponentSwap(NodeId::new("comp-icon-b")),
            },
            InstanceOverride {
                target_path: target_path.to_owned(),
                value: OverrideValue::Text("PropWins".to_owned()),
            },
        ];
        validate_document_invariants(&prop_wins)
            .expect("later @prop swap to IconB must override earlier direct swap");
    }
}

#[test]
fn validate_invariants_rejects_cyclic_prop_component_swap() {
    let mut doc = prop_swap_fixture();
    doc.nodes
        .get_mut(&NodeId::new("card-inst"))
        .expect("card-inst")
        .instance_overrides = vec![InstanceOverride {
        target_path: "@prop:icon_swap".to_owned(),
        value: OverrideValue::ComponentSwap(NodeId::new("comp-card")),
    }];
    assert!(
        matches!(
            validate_document_invariants(&doc),
            Err(DesignError::Validation(_))
        ),
        "cyclic @prop ComponentSwap back to enclosing component must be rejected"
    );
}
