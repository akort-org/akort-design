use super::*;
use crate::error::DesignError;
use crate::ir::{DerivedTextData, PageMeta, PreservedFigData, SourceId, WireGuid};
use crate::kiwi::schema_table::{
    KiwiField, KiwiFieldType, KiwiValue, decode_message_exact_with_limits, encode_binary_schema,
    encode_message_strict_with_budget, try_default_fig_schema,
};

#[test]
fn merge_reserves_modeled_document_clone_bytes_before_cloning() {
    let doc = AkDesignDocument {
        name: "n".repeat(2 * 1024 * 1024),
        version: 1,
        ..AkDesignDocument::default()
    };
    let err = merge_scenes_with_budget_and_limits(
        &doc,
        &doc,
        &doc,
        &RequestMemoryBudget::new(1),
        &DesignLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            ..
        }
    ));
    let roomy = RequestMemoryBudget::new(64 * 1024 * 1024);
    let _ = merge_scenes_with_budget_and_limits(&doc, &doc, &doc, &roomy, &DesignLimits::default())
        .unwrap();
    assert!(roomy.peak_bytes() >= 6 * 1024 * 1024);
    assert_eq!(roomy.current_bytes(), 0);
}

#[test]
fn derived_text_transcode_uses_target_renamed_definition() {
    let mut src = try_default_fig_schema()
        .expect("embedded fig.kiwi.bin schema")
        .clone();
    let add_note = |sc: &mut crate::kiwi::schema_table::KiwiSchema, def: &str, id: u32| {
        let d = &mut sc.defs[sc.defs_by_name[def]];
        let idx = d.fields.len();
        d.fields.push(KiwiField {
            name: "dtNote".into(),
            field_type: Some(KiwiFieldType::String),
            is_array: false,
            value: id,
        });
        d.fields_by_id.insert(id, idx);
        d.fields_by_name.insert("dtNote".into(), idx);
    };
    add_note(&mut src, "DerivedTextData", 77);
    let mut dst = src.clone();
    let mut v2 = dst.defs[dst.defs_by_name["DerivedTextData"]].clone();
    v2.name = "DerivedTextDataV2".into();
    let note_idx = v2.fields_by_name["dtNote"];
    v2.fields[note_idx].value = 88;
    v2.fields_by_id.remove(&77);
    v2.fields_by_id.insert(88, note_idx);
    let v2_idx = dst.defs.len();
    dst.defs.push(v2);
    dst.defs_by_name.insert("DerivedTextDataV2".into(), v2_idx);
    let nc = &mut dst.defs[dst.defs_by_name["NodeChange"]];
    let dt_fi = nc.fields_by_name["derivedTextData"];
    nc.fields[dt_fi].field_type = Some(KiwiFieldType::Named("DerivedTextDataV2".into()));

    let mk_doc = |sc: &crate::kiwi::schema_table::KiwiSchema, dt: Option<Vec<u8>>| {
        let g = WireGuid::new(1, 1);
        let mut derived_text = BTreeMap::new();
        if let Some(raw_kiwi_bytes) = dt {
            derived_text.insert(
                g,
                DerivedTextData {
                    raw_kiwi_bytes,
                    ..DerivedTextData::default()
                },
            );
        }
        let preserved = PreservedFigData {
            schema_blob: encode_binary_schema(sc).unwrap(),
            container_version: 21,
            derived_text,
            source_to_wire: BTreeMap::from([
                (NodeId::new("page-1"), WireGuid::new(0, 1)),
                (NodeId::new("n1"), g),
            ]),
            ..PreservedFigData::default()
        };
        AkDesignDocument {
            name: "dt".into(),
            version: 1,
            pages: vec![PageMeta {
                id: NodeId::new("page-1"),
                name: "P1".into(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("n1")],
            }],
            nodes: BTreeMap::from([(
                NodeId::new("n1"),
                NodeRecord {
                    id: NodeId::new("n1"),
                    source_id: Some(SourceId::new("root.n1").unwrap()),
                    kind: NodeKind::Frame,
                    name: "n1".into(),
                    width: 10.0,
                    height: 10.0,
                    visible: true,
                    opacity: 1.0,
                    order_key: "a0".into(),
                    wire_guid: Some(g),
                    ..NodeRecord::default()
                },
            )]),
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        }
    };
    let (bud, lim) = (RequestMemoryBudget::default(), DesignLimits::default());
    let dt_val = KiwiValue::Object(BTreeMap::from([(
        "dtNote".into(),
        KiwiValue::String("hello-v2".into()),
    )]));
    let (src_bytes, _) =
        encode_message_strict_with_budget(&src, "DerivedTextData", &dt_val, &bud).unwrap();
    let merged = merge_scenes_with_budget_and_limits(
        &mk_doc(&src, None),
        &mk_doc(&dst, None),
        &mk_doc(&src, Some(src_bytes)),
        &bud,
        &lim,
    )
    .unwrap();
    assert!(merged.conflicts.is_empty());
    let out_bytes = &merged.document.preserved.as_ref().unwrap().derived_text[&WireGuid::new(1, 1)]
        .raw_kiwi_bytes;
    let (decoded, _) =
        decode_message_exact_with_limits(&dst, "DerivedTextDataV2", out_bytes, &bud, &lim).unwrap();
    assert_eq!(
        decoded.field("dtNote"),
        Some(&KiwiValue::String("hello-v2".into()))
    );
}
