use std::collections::BTreeMap;

use akort_design::ir::{
    DerivedTextSnapshot, DocumentColorProfile, NodeId, NodeKind, PageMeta, PreservedFigData,
    VectorData, WireGuid,
};
use akort_design::vcs::{merge_scenes, validate_document_invariants};

use crate::common::{make_node, plugin_rec, raw_blob, sample_base_document};

#[test]
fn merge_two_sided_preserves_fig_data_envelope() {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![0x10, 0x20, 0x30],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(0, raw_blob(0, "sha-base-blob", "AQID"))]),
            asset_wire_to_sha256: BTreeMap::from([(
                "wire-base".to_owned(),
                "sha-asset-base".to_owned(),
            )]),
            preserved_videos: BTreeMap::from([(
                "video-base".to_owned(),
                "sha-video-base".to_owned(),
            )]),
            plugin_data: BTreeMap::from([
                (
                    WireGuid::new(1, 1),
                    vec![plugin_rec("akort", "base_key", "base_val")],
                ),
                (
                    WireGuid::new(1, 4),
                    vec![
                        plugin_rec("akort", "tag", "first"),
                        plugin_rec("akort", "tag", "second"),
                    ],
                ),
            ]),
            shared_plugin_data: BTreeMap::from([(
                WireGuid::new(1, 1),
                BTreeMap::from([(
                    "ns.base".to_owned(),
                    BTreeMap::from([("k0".to_owned(), "v0".to_owned())]),
                )]),
            )]),
            raw_node_changes: BTreeMap::from([
                (
                    WireGuid::new(1, 1),
                    serde_json::json!({"name": "Dashboard"}),
                ),
                (WireGuid::new(1, 4), serde_json::json!({"name": "Title"})),
            ]),
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), WireGuid::new(0, 1)),
                (NodeId::new("dashboard"), WireGuid::new(1, 1)),
                (NodeId::new("header"), WireGuid::new(1, 2)),
                (NodeId::new("body"), WireGuid::new(1, 3)),
                (NodeId::new("title"), WireGuid::new(1, 4)),
            ]),
            baseline_node_digests: BTreeMap::from([(
                NodeId::new("dashboard"),
                "digest-dash".to_owned(),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .width = 1280.0;
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p.blobs.insert(1, raw_blob(1, "sha-ours-blob", "BAUG"));
    ours_p
        .asset_wire_to_sha256
        .insert("wire-ours".to_owned(), "sha-asset-ours".to_owned());
    ours_p
        .preserved_videos
        .insert("video-ours".to_owned(), "sha-video-ours".to_owned());
    ours_p
        .plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .push(plugin_rec("akort", "ours_shared_key", "ours_shared_val"));
    ours_p.plugin_data.insert(
        WireGuid::new(1, 2),
        vec![plugin_rec("akort", "ours_key", "ours_val")],
    );
    ours_p
        .shared_plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .insert(
            "ns.ours".to_owned(),
            BTreeMap::from([("k1".to_owned(), "v1".to_owned())]),
        );
    ours_p
        .raw_node_changes
        .insert(WireGuid::new(1, 2), serde_json::json!({"name": "Header"}));

    let mut theirs = base.clone();
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .name = "Main Content".to_owned();
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p
        .blobs
        .insert(2, raw_blob(2, "sha-theirs-blob", "BwgJ"));
    theirs_p
        .asset_wire_to_sha256
        .insert("wire-theirs".to_owned(), "sha-asset-theirs".to_owned());
    theirs_p
        .preserved_videos
        .insert("video-theirs".to_owned(), "sha-video-theirs".to_owned());
    theirs_p
        .plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .push(plugin_rec(
            "akort",
            "theirs_shared_key",
            "theirs_shared_val",
        ));
    theirs_p.plugin_data.insert(
        WireGuid::new(1, 3),
        vec![plugin_rec("akort", "theirs_key", "theirs_val")],
    );
    theirs_p
        .shared_plugin_data
        .entry(WireGuid::new(1, 1))
        .or_default()
        .insert(
            "ns.theirs".to_owned(),
            BTreeMap::from([("k2".to_owned(), "v2".to_owned())]),
        );
    theirs_p
        .raw_node_changes
        .insert(WireGuid::new(1, 3), serde_json::json!({"name": "Body"}));

    let merged = merge_scenes(&base, &ours, &theirs).expect("two-sided merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc must satisfy invariants");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("two-sided clean merge must retain PreservedFigData");
    assert_eq!(preserved.schema_blob, vec![0x10, 0x20, 0x30]);
    assert_eq!(preserved.container_version, 21);
    assert!(preserved.blobs.contains_key(&0));
    assert!(preserved.blobs.contains_key(&1));
    assert!(preserved.blobs.contains_key(&2));
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire-base")
            .map(String::as_str),
        Some("sha-asset-base")
    );
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire-ours")
            .map(String::as_str),
        Some("sha-asset-ours")
    );
    assert_eq!(
        preserved
            .asset_wire_to_sha256
            .get("wire-theirs")
            .map(String::as_str),
        Some("sha-asset-theirs")
    );
    assert_eq!(
        preserved
            .preserved_videos
            .get("video-base")
            .map(String::as_str),
        Some("sha-video-base")
    );
    assert_eq!(
        preserved
            .preserved_videos
            .get("video-ours")
            .map(String::as_str),
        Some("sha-video-ours")
    );
    assert_eq!(
        preserved
            .preserved_videos
            .get("video-theirs")
            .map(String::as_str),
        Some("sha-video-theirs")
    );
    assert!(preserved.plugin_data.contains_key(&WireGuid::new(1, 1)));
    assert!(preserved.plugin_data.contains_key(&WireGuid::new(1, 2)));
    assert!(preserved.plugin_data.contains_key(&WireGuid::new(1, 3)));
    let dash_plugins = preserved
        .plugin_data
        .get(&WireGuid::new(1, 1))
        .expect("dashboard plugin_data");
    assert!(
        dash_plugins
            .iter()
            .any(|r| r.plugin_id == "akort" && r.key == "base_key" && r.value == "base_val")
    );
    assert!(dash_plugins.iter().any(|r| {
        r.plugin_id == "akort" && r.key == "ours_shared_key" && r.value == "ours_shared_val"
    }));
    assert!(dash_plugins.iter().any(|r| {
        r.plugin_id == "akort" && r.key == "theirs_shared_key" && r.value == "theirs_shared_val"
    }));
    let shared_ns = preserved
        .shared_plugin_data
        .get(&WireGuid::new(1, 1))
        .expect("shared_plugin_data for dashboard");
    assert!(shared_ns.contains_key("ns.base"));
    assert!(shared_ns.contains_key("ns.ours"));
    assert!(shared_ns.contains_key("ns.theirs"));
    // Untouched identical plugin_data with repeated keys must be preserved verbatim.
    let title_plugins = preserved
        .plugin_data
        .get(&WireGuid::new(1, 4))
        .expect("title plugin_data");
    assert_eq!(title_plugins.len(), 2);
    assert_eq!(title_plugins[0].value, "first");
    assert_eq!(title_plugins[1].value, "second");

    // Stale raw_node_changes on 1:1 must be invalidated after two-sided sidecar merge, while untouched/single-sided nodes keep theirs.
    assert!(
        !preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 1))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 2))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 3))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 4))
    );
    assert_eq!(
        preserved.source_to_wire.get(&NodeId::new("page-1")),
        Some(&WireGuid::new(0, 1))
    );
    assert_eq!(
        preserved
            .baseline_node_digests
            .get(&NodeId::new("dashboard"))
            .map(String::as_str),
        Some("digest-dash")
    );
}

#[test]
fn merge_reconciles_colliding_blob_indices_across_branches() {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(0, raw_blob(0, "sha-base-0", "AAAA"))]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    let mut vec_ours = make_node(
        "vec-ours",
        Some("dashboard.vec-ours"),
        NodeKind::Vector,
        "Ours Vector",
        Some("body"),
        48.0,
        48.0,
    );
    vec_ours.order_key = "a0".to_owned();
    vec_ours.vector = Some(VectorData {
        network_blob_index: Some(1),
        fill_geometry_blobs: vec![1],
        ..VectorData::default()
    });
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_ours.id.clone());
    ours.nodes.insert(vec_ours.id.clone(), vec_ours);
    ours.preserved
        .as_mut()
        .expect("ours preserved")
        .blobs
        .insert(1, raw_blob(1, "sha-ours-blob-1", "T1VSUw=="));

    let mut theirs = base.clone();
    let mut vec_theirs = make_node(
        "vec-theirs",
        Some("dashboard.vec-theirs"),
        NodeKind::Vector,
        "Theirs Vector",
        Some("body"),
        64.0,
        64.0,
    );
    vec_theirs.order_key = "a1".to_owned();
    vec_theirs.wire_guid = Some(WireGuid::new(1, 77));
    vec_theirs.vector = Some(VectorData {
        network_blob_index: Some(1),
        fill_geometry_blobs: vec![1],
        stroke_geometry_blobs: vec![1],
        ..VectorData::default()
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_theirs.id.clone());
    theirs.nodes.insert(vec_theirs.id.clone(), vec_theirs);
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p
        .blobs
        .insert(1, raw_blob(1, "sha-theirs-blob-1", "VEhFSVJT"));
    theirs_p.derived_text.insert(
        WireGuid::new(1, 77),
        DerivedTextSnapshot {
            raw_json: serde_json::json!({ "glyphs": [{ "commandsBlob": 1 }] }),
            glyph_blobs: vec![1],
        },
    );

    let merged = merge_scenes(&base, &ours, &theirs).expect("blob collision merge must succeed");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(
        preserved.blobs.get(&1).map(|b| b.sha256.as_str()),
        Some("sha-ours-blob-1")
    );
    let theirs_vec_node = merged
        .document
        .nodes
        .get(&NodeId::new("vec-theirs"))
        .expect("vec-theirs");
    let remapped_idx = theirs_vec_node
        .vector
        .as_ref()
        .expect("vec-theirs vector")
        .network_blob_index
        .expect("remapped network_blob_index");
    assert_ne!(remapped_idx, 1);
    assert_eq!(
        preserved
            .blobs
            .get(&remapped_idx)
            .map(|b| b.sha256.as_str()),
        Some("sha-theirs-blob-1")
    );
    assert_eq!(
        theirs_vec_node
            .vector
            .as_ref()
            .expect("vector")
            .fill_geometry_blobs,
        vec![remapped_idx]
    );
    assert_eq!(
        theirs_vec_node
            .vector
            .as_ref()
            .expect("vector")
            .stroke_geometry_blobs,
        vec![remapped_idx]
    );
    let dt = preserved
        .derived_text
        .get(&WireGuid::new(1, 77))
        .expect("theirs derived_text");
    assert_eq!(dt.glyph_blobs, vec![remapped_idx]);
    assert_eq!(
        dt.raw_json["glyphs"][0]["commandsBlob"],
        serde_json::json!(remapped_idx)
    );
}

#[test]
fn merge_same_vector_colliding_blob_index_emits_conflict_and_preserves_both_blobs() {
    let mut base = sample_base_document();
    let mut shared_vec = make_node(
        "shared-vec",
        Some("dashboard.shared-vec"),
        NodeKind::Vector,
        "Shared Vector",
        Some("body"),
        48.0,
        48.0,
    );
    shared_vec.order_key = "a0".to_owned();
    shared_vec.wire_guid = Some(WireGuid::new(1, 88));
    shared_vec.vector = Some(VectorData {
        network_blob_index: Some(0),
        ..VectorData::default()
    });
    base.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(shared_vec.id.clone());
    base.nodes.insert(shared_vec.id.clone(), shared_vec);
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![1, 2, 3],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(0, raw_blob(0, "sha-base-0", "AAAA"))]),
            source_to_wire: BTreeMap::from([(NodeId::new("shared-vec"), WireGuid::new(1, 88))]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    // Both branches edit the same vector to blob index 1 with DIFFERENT payloads.
    let mut ours = base.clone();
    ours.nodes
        .get_mut(&NodeId::new("shared-vec"))
        .expect("shared-vec")
        .vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p
        .blobs
        .insert(1, raw_blob(1, "sha-ours-1", "T1VSUw=="));
    ours_p.node_unmodeled_fields.insert(
        WireGuid::new(1, 88),
        BTreeMap::from([("commandsBlob".to_owned(), serde_json::json!(1))]),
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
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p
        .blobs
        .insert(1, raw_blob(1, "sha-theirs-1", "VEhFSVJT"));

    let merged = merge_scenes(&base, &ours, &theirs).expect("merge returns conflict + both blobs");
    validate_document_invariants(&merged.document).expect("merged doc valid");

    // Must detect a vector conflict (`1` vs remapped `2`) instead of silently treating them equal.
    assert!(
        merged
            .conflicts
            .iter()
            .any(|c| c.node_id == "source:dashboard.shared-vec" && c.property == "vector")
    );
    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");
    assert_eq!(
        preserved.blobs.get(&1).map(|b| b.sha256.as_str()),
        Some("sha-ours-1")
    );
    assert_eq!(
        preserved.blobs.get(&2).map(|b| b.sha256.as_str()),
        Some("sha-theirs-1")
    );
    // Ours-only unmodeled field must stay at `1`, never rewritten to `theirs`'s `2`.
    assert_eq!(
        preserved
            .node_unmodeled_fields
            .get(&WireGuid::new(1, 88))
            .and_then(|m| m.get("commandsBlob")),
        Some(&serde_json::json!(1))
    );
}

#[test]
fn merge_remaps_non_colliding_branch_guids_and_colliding_page_guids() {
    let mut base = sample_base_document();
    base.nodes
        .get_mut(&NodeId::new("dashboard"))
        .expect("dashboard")
        .wire_guid = Some(WireGuid::new(1, 1));
    base.nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(WireGuid::new(1, 2));
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![7, 8, 9],
            container_version: 21,
            color_profile: DocumentColorProfile::Srgb,
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), WireGuid::new(0, 1)),
                (NodeId::new("dashboard"), WireGuid::new(1, 1)),
                (NodeId::new("header"), WireGuid::new(1, 2)),
            ]),
            raw_node_changes: BTreeMap::from([(
                WireGuid::new(1, 1),
                serde_json::json!({
                    "guid": { "sessionID": 1, "localID": 1 },
                    "parentIndex": { "guid": { "sessionID": 0, "localID": 1 }, "position": "a0" },
                }),
            )]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    // Ours adds page-ours with GUID 0:10 and keeps header at GUID 1:2.
    let mut ours = base.clone();
    ours.pages.push(PageMeta {
        id: NodeId::new("page-ours"),
        name: "Ours Page".to_owned(),
        background: None,
        root_children: Vec::new(),
    });
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p
        .source_to_wire
        .insert(NodeId::new("page-ours"), WireGuid::new(0, 10));
    ours_p.plugin_data.insert(
        WireGuid::new(0, 10),
        vec![plugin_rec("akort", "page_owner", "ours")],
    );

    // Theirs adds page-theirs (GUID 0:10) with a child carrying raw_node_changes pointing to 0:10, and renumbers header to 2:99.
    let mut theirs = base.clone();
    let mut theirs_child = make_node(
        "theirs-page-child",
        Some("theirs.page-child"),
        NodeKind::Frame,
        "Theirs Child",
        None,
        320.0,
        200.0,
    );
    theirs_child.is_artboard = true;
    theirs_child.order_key = "a0".to_owned();
    theirs_child.wire_guid = Some(WireGuid::new(1, 60));
    theirs.nodes.insert(theirs_child.id.clone(), theirs_child);
    theirs.pages.push(PageMeta {
        id: NodeId::new("page-theirs"),
        name: "Theirs Page".to_owned(),
        background: None,
        root_children: vec![NodeId::new("theirs-page-child")],
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("header"))
        .expect("header")
        .wire_guid = Some(WireGuid::new(2, 99));
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p
        .source_to_wire
        .insert(NodeId::new("page-theirs"), WireGuid::new(0, 10));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("theirs-page-child"), WireGuid::new(1, 60));
    theirs_p
        .source_to_wire
        .insert(NodeId::new("header"), WireGuid::new(2, 99));
    theirs_p.plugin_data.insert(
        WireGuid::new(0, 10),
        vec![plugin_rec("akort", "page_owner", "theirs")],
    );
    theirs_p.plugin_data.insert(
        WireGuid::new(2, 99),
        vec![plugin_rec("akort", "from_theirs", "merged_on_header")],
    );
    theirs_p.raw_node_changes.insert(
        WireGuid::new(1, 60),
        serde_json::json!({
            "guid": { "sessionID": 1, "localID": 60 },
            "parentIndex": { "guid": { "sessionID": 0, "localID": 10 }, "position": "a0" },
        }),
    );

    let merged =
        merge_scenes(&base, &ours, &theirs).expect("merge must reconcile branch & page guids");
    assert!(merged.conflicts.is_empty());
    validate_document_invariants(&merged.document).expect("merged doc valid");

    let preserved = merged
        .document
        .preserved
        .as_ref()
        .expect("preserved retained");

    // Non-colliding branch GUID 2:99 on theirs's `header` must merge its sidecars onto authoritative 1:2.
    assert_eq!(
        merged.document.nodes[&NodeId::new("header")].wire_guid,
        Some(WireGuid::new(1, 2))
    );
    assert!(
        preserved
            .plugin_data
            .get(&WireGuid::new(1, 2))
            .is_some_and(|recs| recs
                .iter()
                .any(|r| r.key == "from_theirs" && r.value == "merged_on_header"))
    );
    assert!(!preserved.plugin_data.contains_key(&WireGuid::new(2, 99)));

    // Colliding page GUIDs 0:10 on page-ours and page-theirs must be separated cleanly.
    let g_ours = *preserved
        .source_to_wire
        .get(&NodeId::new("page-ours"))
        .expect("page-ours guid");
    let g_theirs = *preserved
        .source_to_wire
        .get(&NodeId::new("page-theirs"))
        .expect("page-theirs guid");
    assert_ne!(g_ours, g_theirs);
    assert_eq!(
        preserved
            .plugin_data
            .get(&g_ours)
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("ours")
    );
    assert_eq!(
        preserved
            .plugin_data
            .get(&g_theirs)
            .and_then(|v| v.first())
            .map(|r| r.value.as_str()),
        Some("theirs")
    );

    // Child's stale raw_node_changes referencing reminted page GUID 0:10 must be dropped; untouched dashboard raw_node_changes stays.
    assert!(
        merged
            .document
            .nodes
            .contains_key(&NodeId::new("theirs-page-child"))
    );
    assert!(
        !preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 60))
    );
    assert!(
        preserved
            .raw_node_changes
            .contains_key(&WireGuid::new(1, 1))
    );
}

#[test]
fn merge_incompatible_container_version_retains_premerged_blobs() {
    let mut base = sample_base_document();
    base.preserved = Some(
        PreservedFigData {
            schema_blob: vec![7, 8, 9],
            container_version: 20,
            color_profile: DocumentColorProfile::Srgb,
            blobs: BTreeMap::from([(0, raw_blob(0, "sha-base-0", "QkFTRTA="))]),
            ..PreservedFigData::default()
        }
        .into(),
    );

    let mut ours = base.clone();
    let mut vec_ours = make_node(
        "vec-ours",
        Some("dashboard.vec-ours"),
        NodeKind::Vector,
        "Ours Vector",
        Some("body"),
        24.0,
        24.0,
    );
    vec_ours.order_key = "a0".to_owned();
    vec_ours.vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    ours.nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_ours.id.clone());
    ours.nodes.insert(vec_ours.id.clone(), vec_ours);
    let ours_p = ours.preserved.as_mut().expect("ours preserved");
    ours_p.container_version = 21;
    ours_p
        .blobs
        .insert(1, raw_blob(1, "sha-ours-1", "T1VSUzE="));

    let mut theirs = base.clone();
    let mut vec_theirs = make_node(
        "vec-theirs",
        Some("dashboard.vec-theirs"),
        NodeKind::Vector,
        "Theirs Vector",
        Some("body"),
        24.0,
        24.0,
    );
    vec_theirs.order_key = "a1".to_owned();
    vec_theirs.vector = Some(VectorData {
        network_blob_index: Some(1),
        ..VectorData::default()
    });
    theirs
        .nodes
        .get_mut(&NodeId::new("body"))
        .expect("body")
        .children
        .push(vec_theirs.id.clone());
    theirs.nodes.insert(vec_theirs.id.clone(), vec_theirs);
    let theirs_p = theirs.preserved.as_mut().expect("theirs preserved");
    theirs_p.container_version = 22;
    theirs_p
        .blobs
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
    assert_eq!(
        preserved.blobs.get(&1).map(|b| b.sha256.as_str()),
        Some("sha-ours-1")
    );
    let remapped_idx = merged.document.nodes[&NodeId::new("vec-theirs")]
        .vector
        .as_ref()
        .and_then(|v| v.network_blob_index)
        .expect("theirs vector retains remapped blob index");
    assert_ne!(remapped_idx, 1);
    assert_eq!(
        preserved
            .blobs
            .get(&remapped_idx)
            .map(|b| b.sha256.as_str()),
        Some("sha-theirs-1")
    );

    // If a surviving vector still references a truly missing blob index, emit an explicit conflict.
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
    assert!(
        merged_missing
            .conflicts
            .iter()
            .any(|c| c.node_id == "blob:99" && c.property == "existence")
    );
}
