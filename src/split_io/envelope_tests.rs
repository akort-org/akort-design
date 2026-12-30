use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::ir::{DerivedTextGlyph, NodeRecord, WireByteRange, WireNodeSlice};
use crate::split_io::populate_baseline_digests;

const PEAK_LIMIT: &str = "MAX_PEAK_REQUEST_BYTES";

fn one<K: Ord, V>(key: K, value: V) -> BTreeMap<K, V> {
    BTreeMap::from([(key, value)])
}

fn text(value: &str) -> String {
    value.to_owned()
}

fn full_preserved() -> PreservedFigData {
    let wg = WireGuid::new(1, 1);
    PreservedFigData {
        schema_blob: (0..=255).cycle().take(4_000).collect(),
        container_version: 7,
        color_profile: DocumentColorProfile::Srgb,
        wire_store: CompactWireStore {
            message_deflated: vec![0xff; 100],
            message_uncompressed_len: 4,
            data_sha256: text("aa"),
            node_slices: one(
                wg,
                vec![WireNodeSlice {
                    range: WireByteRange::new(0, 4),
                    ..WireNodeSlice::default()
                }],
            ),
            blob_slices: vec![Default::default()],
            header_field_ranges: vec![WireByteRange::new(1, 2)],
            render_only: None,
        },
        node_unmodeled_fields: one(
            wg,
            one(
                text("f"),
                RawWireField {
                    kiwi_bytes: vec![1, 2],
                },
            ),
        ),
        node_field_presence: one(
            wg,
            FieldPresenceMask {
                present_fields: BTreeSet::from([text("a")]),
                omitted_fields: BTreeSet::from([text("b")]),
            },
        ),
        derived_text: one(
            wg,
            DerivedTextData {
                glyphs: vec![DerivedTextGlyph::default()],
                glyph_blobs: vec![1],
                raw_kiwi_bytes: vec![9; 2_000],
                truncation_start_index: Some(3),
                is_blank_layout: false,
                style_overrides: BTreeMap::new(),
            },
        ),
        derived_symbol_text: one(text("1:1/2:2"), DerivedSymbolText::default()),
        saved_geometry: one(wg, SavedLayoutGeometry::default()),
        extra_blobs: one(3, RawBlobRef::default()),
        resource_guids: one(text("style:s"), wg),
        mode_order: one(text("c"), vec![text("m\"1\"")]),
        plugin_data: one(wg, vec![PluginDataRecord::default()]),
        shared_plugin_data: one(wg, one(text("ns"), one(text("k"), text("v")))),
        preserved_videos: one(text("v"), text("AAAA")),
        asset_wire_to_sha256: one(text("w"), text("bb")),
        image_thumbnails: one(text("bb"), text("cc")),
        source_to_wire: one(NodeId::new("n1"), wg),
        baseline_node_digests: one(NodeId::new("n1"), text("d1")),
        baseline_collection_digests: one(text("c"), text("d2")),
        baseline_variable_digests: one(text("c.v"), text("d3")),
        baseline_style_digests: one(text("s"), text("d4")),
        text_level: 1,
    }
}

fn doc_with_node() -> AkDesignDocument {
    let id = NodeId::new("n1");
    let node = NodeRecord {
        id: id.clone(),
        wire_guid: Some(WireGuid::new(1, 1)),
        ..NodeRecord::default()
    };
    AkDesignDocument {
        color_profile: DocumentColorProfile::DisplayP3,
        nodes: one(id, node),
        ..AkDesignDocument::default()
    }
}

#[test]
fn view_matches_preserved_struct_bytes_with_every_field_populated() {
    let preserved = full_preserved();
    let mut expected = preserved.clone();
    expected.color_profile = DocumentColorProfile::DisplayP3;
    expected.source_to_wire = one(NodeId::new("n2"), WireGuid::new(2, 2));
    expected.baseline_node_digests = one(NodeId::new("n2"), text("e1"));
    expected.baseline_collection_digests = one(text("c2"), text("e2"));
    expected.baseline_variable_digests = one(text("c2.v"), text("e3"));
    expected.baseline_style_digests = one(text("s2"), text("e4"));
    let reconciled = ReconciledBaselines {
        color_profile: expected.color_profile,
        source_to_wire: Cow::Borrowed(&expected.source_to_wire),
        digests: BaselineDigests {
            nodes: expected.baseline_node_digests.clone(),
            collections: expected.baseline_collection_digests.clone(),
            variables: expected.baseline_variable_digests.clone(),
            styles: expected.baseline_style_digests.clone(),
        },
    };
    let budget = RequestMemoryBudget::default();
    let (bytes, reservation) =
        encode_fig_envelope_sidecar(&preserved, &reconciled, &budget).unwrap();
    assert_eq!(bytes, serde_json::to_vec_pretty(&expected).unwrap());
    assert_eq!(reservation.bytes(), bytes.len());
}

#[test]
fn sidecar_reconciles_or_populates_and_charges_only_its_output() {
    let doc = doc_with_node();
    let with_baselines = full_preserved();
    let mut reconciled = with_baselines.clone();
    reconciled.color_profile = DocumentColorProfile::DisplayP3;
    reconciled.baseline_collection_digests.clear();
    reconciled.baseline_variable_digests.clear();
    reconciled.baseline_style_digests.clear();

    let mut without_baselines = reconciled.clone();
    without_baselines.color_profile = DocumentColorProfile::Srgb;
    without_baselines.baseline_node_digests.clear();
    let mut populated = without_baselines.clone();
    populate_baseline_digests(&mut populated, &doc);

    for (input, expected) in [
        (&with_baselines, &reconciled),
        (&without_baselines, &populated),
    ] {
        let budget = RequestMemoryBudget::default();
        let (bytes, reservation) = serialize_fig_envelope_sidecar(input, &doc, &budget).unwrap();
        assert_eq!(bytes, serde_json::to_vec_pretty(expected).unwrap());
        assert_eq!(budget.current_bytes(), bytes.len());
        drop(reservation);

        let short = RequestMemoryBudget::new(budget.peak_bytes() - 1);
        let err = serialize_fig_envelope_sidecar(input, &doc, &short).unwrap_err();
        assert!(matches!(err, DesignError::LimitExceeded { limit, .. } if limit == PEAK_LIMIT));
        assert_eq!(short.current_bytes(), 0);
    }
}

#[test]
fn comparer_reports_budget_errors_but_treats_undecodable_stores_as_different() {
    let mut a = full_preserved();
    a.schema_blob.clear();
    let mut b = a.clone();
    b.wire_store.data_sha256 = text("cc");
    let wg = WireGuid::new(1, 1);

    let ample = RequestMemoryBudget::default();
    let mut comparer = WireRecordComparer::new(&a, &b, &ample);
    assert!(!comparer.same_retained_wire_record(wg).unwrap());

    let tiny = RequestMemoryBudget::new(1);
    let mut comparer = WireRecordComparer::new(&a, &b, &tiny);
    let err = comparer.same_retained_wire_record(wg).unwrap_err();
    assert!(matches!(err, DesignError::LimitExceeded { limit, .. } if limit == PEAK_LIMIT));
}
