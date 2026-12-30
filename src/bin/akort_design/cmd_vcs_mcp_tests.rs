use std::fs;
use std::path::Path;

use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, AssetStore, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue,
    PageMeta, Paint, SourceId, TextData,
};
use akort_design::kiwi::convert::{
    compile_fig, compile_fig_with_budget_and_limits, import_fig, import_fig_with_budget_and_limits,
};
use akort_design::limits::{
    DesignLimits, MAX_PEAK_REQUEST_BYTES, MemoryReservation, RequestMemoryBudget,
};

use crate::io_util::{create_private_temp_dir, read_regular_file_budgeted};

use super::{document_retained_bytes, retained_uncovered_bytes, run_vcs_merge_with_budget};

fn load_fig_retained(
    path: &Path,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> (AkDesignDocument, AssetStore, MemoryReservation) {
    let (bytes, res) =
        read_regular_file_budgeted(path, limits.max_fig_input_bytes, budget).expect("read fig");
    let (doc, assets) =
        import_fig_with_budget_and_limits(&bytes, budget, limits).expect("import fig");
    drop((bytes, res));
    let retained = budget
        .try_reserve(retained_uncovered_bytes(&doc, Some(&assets)))
        .expect("reserve retained");
    (doc, assets, retained)
}

fn build_base_document() -> AkDesignDocument {
    let page_id = NodeId::new("page-1");
    let frame_id = NodeId::new("root-frame");
    let node_a_id = NodeId::new("node-a");
    let node_b_id = NodeId::new("node-b");

    let mut doc = AkDesignDocument {
        name: "BudgetMerge".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id.clone(),
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![frame_id.clone()],
        }],
        ..AkDesignDocument::default()
    };

    doc.nodes.insert(
        frame_id.clone(),
        NodeRecord {
            id: frame_id.clone(),
            source_id: Some(SourceId::new("root-frame").expect("frame source id")),
            parent: Some(page_id),
            children: vec![node_a_id.clone(), node_b_id.clone()],
            kind: NodeKind::Frame,
            name: "RootFrame".to_owned(),
            width: 400.0,
            height: 300.0,
            ..NodeRecord::default()
        },
    );
    doc.nodes.insert(
        node_a_id.clone(),
        NodeRecord {
            id: node_a_id.clone(),
            source_id: Some(SourceId::new("node-a").expect("node-a source id")),
            parent: Some(frame_id.clone()),
            kind: NodeKind::Rectangle,
            name: "NodeA".to_owned(),
            width: 100.0,
            height: 60.0,
            ..NodeRecord::default()
        },
    );
    doc.nodes.insert(
        node_b_id.clone(),
        NodeRecord {
            id: node_b_id,
            source_id: Some(SourceId::new("node-b").expect("node-b source id")),
            parent: Some(frame_id),
            kind: NodeKind::Rectangle,
            name: "NodeB".to_owned(),
            width: 120.0,
            height: 80.0,
            ..NodeRecord::default()
        },
    );
    doc
}

fn find_node_by_source_id<'a>(doc: &'a AkDesignDocument, sid: &str) -> &'a NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.source_id.as_ref().map(SourceId::as_str) == Some(sid))
        .unwrap_or_else(|| panic!("missing node with source_id `{sid}`"))
}

fn find_node_by_source_id_mut<'a>(doc: &'a mut AkDesignDocument, sid: &str) -> &'a mut NodeRecord {
    doc.nodes
        .values_mut()
        .find(|n| n.source_id.as_ref().map(SourceId::as_str) == Some(sid))
        .unwrap_or_else(|| panic!("missing node with source_id `{sid}`"))
}

#[test]
fn vcs_merge_single_shared_request_budget_enforces_peak() {
    let tmp = create_private_temp_dir("akort-vcs-budget").expect("temp dir");
    let base_bytes =
        compile_fig(&build_base_document(), &AssetStore::new(), None).expect("compile base");
    let (base_rt, base_assets) = import_fig(&base_bytes).expect("import base");

    let mut ours_doc = base_rt.clone();
    let ours_a = find_node_by_source_id_mut(&mut ours_doc, "node-a");
    ours_a.name = "NodeA-Ours".to_owned();
    ours_a.width = 140.0;
    let ours_bytes = compile_fig(&ours_doc, &base_assets, None).expect("compile ours");

    let mut theirs_doc = base_rt;
    let theirs_b = find_node_by_source_id_mut(&mut theirs_doc, "node-b");
    theirs_b.name = "NodeB-Theirs".to_owned();
    theirs_b.height = 110.0;
    let theirs_bytes = compile_fig(&theirs_doc, &base_assets, None).expect("compile theirs");

    let base_path = tmp.path().join("base.fig");
    let ours_path = tmp.path().join("ours.fig");
    let theirs_path = tmp.path().join("theirs.fig");
    let out1 = tmp.path().join("merged-roomy.fig");
    let out2 = tmp.path().join("merged-tight.fig");
    let out3 = tmp.path().join("merged-just-above.fig");
    let out4 = tmp.path().join("merged-tiny-limit.fig");
    let out5 = tmp.path().join("merged-imports-only-cap.fig");

    fs::write(&base_path, &base_bytes).expect("write base");
    fs::write(&ours_path, &ours_bytes).expect("write ours");
    fs::write(&theirs_path, &theirs_bytes).expect("write theirs");

    let base_s = base_path.to_str().expect("base path utf8");
    let ours_s = ours_path.to_str().expect("ours path utf8");
    let theirs_s = theirs_path.to_str().expect("theirs path utf8");
    let out1_s = out1.to_str().expect("out1 path utf8");
    let out2_s = out2.to_str().expect("out2 path utf8");
    let out3_s = out3.to_str().expect("out3 path utf8");
    let out4_s = out4.to_str().expect("out4 path utf8");
    let out5_s = out5.to_str().expect("out5 path utf8");
    let limits = DesignLimits::default();

    let import_probe = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let (probe_doc, probe_assets) =
        import_fig_with_budget_and_limits(&ours_bytes, &import_probe, &limits)
            .expect("standalone import ours");
    let import_single_peak = import_probe.peak_bytes();
    let retained_min = document_retained_bytes(&probe_doc);
    assert!(
        import_single_peak > 0,
        "standalone import must charge budget"
    );
    assert!(
        retained_min > 0,
        "modeled document retained bytes must be non-zero"
    );

    let compile_probe = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let _ = compile_fig_with_budget_and_limits(
        &probe_doc,
        &probe_assets,
        None,
        &compile_probe,
        &limits,
    )
    .expect("standalone compile ours");
    let compile_single_peak = compile_probe.peak_bytes();
    assert!(
        compile_single_peak > 0,
        "standalone compile must charge budget"
    );
    assert_eq!(compile_probe.current_bytes(), 0);
    drop((probe_doc, probe_assets));
    assert_eq!(import_probe.current_bytes(), 0);

    let imports_probe = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let (o_doc, o_assets, o_res) = load_fig_retained(&ours_path, &imports_probe, &limits);
    let (t_doc, t_assets, t_res) = load_fig_retained(&theirs_path, &imports_probe, &limits);
    let (b_doc, b_assets, b_res) = load_fig_retained(&base_path, &imports_probe, &limits);
    let three_imports_only_peak = imports_probe.peak_bytes();
    drop((
        o_doc, o_assets, o_res, t_doc, t_assets, t_res, b_doc, b_assets, b_res,
    ));
    assert_eq!(imports_probe.current_bytes(), 0);
    assert!(
        three_imports_only_peak > import_single_peak,
        "three live imports peak ({three_imports_only_peak}) must exceed single import ({import_single_peak})"
    );

    let roomy = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let code1 = run_vcs_merge_with_budget(
        base_s,
        ours_s,
        theirs_s,
        Some("design.fig"),
        Some(out1_s),
        false,
        &roomy,
        &limits,
    )
    .expect("roomy merge must succeed");
    assert_eq!(code1, 0, "clean merge must exit 0");
    assert_eq!(
        roomy.current_bytes(),
        0,
        "roomy budget must release all reservations"
    );
    let measured_peak = roomy.peak_bytes();
    assert!(
        measured_peak > import_single_peak,
        "shared merge peak ({measured_peak}) must strictly exceed standalone import peak ({import_single_peak})"
    );
    assert!(
        measured_peak > compile_single_peak,
        "shared merge peak ({measured_peak}) must strictly exceed standalone compile peak ({compile_single_peak})"
    );
    assert!(
        measured_peak > retained_min.saturating_mul(3),
        "shared merge peak ({measured_peak}) must strictly exceed 3x retained document bytes ({})",
        retained_min.saturating_mul(3)
    );
    assert!(
        measured_peak > three_imports_only_peak,
        "shared merge peak ({measured_peak}) must strictly exceed 3 live imports peak ({three_imports_only_peak})"
    );

    let imports_only_cap = RequestMemoryBudget::new(three_imports_only_peak);
    let cap_err = run_vcs_merge_with_budget(
        base_s,
        ours_s,
        theirs_s,
        Some("design.fig"),
        Some(out5_s),
        false,
        &imports_only_cap,
        &limits,
    )
    .expect_err("imports-only peak budget must fail during merge/compile");
    assert!(
        matches!(
            cap_err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "expected MAX_PEAK_REQUEST_BYTES for imports-only cap, got {cap_err:?}"
    );
    assert_eq!(
        imports_only_cap.current_bytes(),
        0,
        "imports-only cap failure must release all reservations"
    );
    assert!(
        !out5.exists(),
        "imports-only cap failure must not write output"
    );

    let merged_bytes = fs::read(&out1).expect("read merged output");
    let (merged_doc, _) = import_fig(&merged_bytes).expect("import merged output");
    let merged_a = find_node_by_source_id(&merged_doc, "node-a");
    let merged_b = find_node_by_source_id(&merged_doc, "node-b");
    assert_eq!(merged_a.name, "NodeA-Ours");
    assert!((merged_a.width - 140.0).abs() < 0.01);
    assert_eq!(merged_b.name, "NodeB-Theirs");
    assert!((merged_b.height - 110.0).abs() < 0.01);

    let tight = RequestMemoryBudget::new(measured_peak.saturating_sub(1));
    let err = run_vcs_merge_with_budget(
        base_s,
        ours_s,
        theirs_s,
        Some("design.fig"),
        Some(out2_s),
        false,
        &tight,
        &limits,
    )
    .expect_err("budget below measured peak must fail");
    assert!(
        matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "expected MAX_PEAK_REQUEST_BYTES LimitExceeded, got {err:?}"
    );
    assert_eq!(
        tight.current_bytes(),
        0,
        "failed merge must release all reservations"
    );
    assert!(!out2.exists(), "failed merge must not write output");

    let just_above = RequestMemoryBudget::new(
        measured_peak
            .saturating_add(4096)
            .min(MAX_PEAK_REQUEST_BYTES),
    );
    let code3 = run_vcs_merge_with_budget(
        base_s,
        ours_s,
        theirs_s,
        Some("design.fig"),
        Some(out3_s),
        false,
        &just_above,
        &limits,
    )
    .expect("budget just above measured peak must succeed");
    assert_eq!(code3, 0, "just-above merge must exit 0");
    assert_eq!(
        just_above.current_bytes(),
        0,
        "just-above budget must release all reservations"
    );
    assert!(out3.exists(), "just-above merge must write output");

    let tiny_limits = DesignLimits {
        max_peak_request_bytes: 1,
        ..DesignLimits::default()
    };
    let tiny_budget = RequestMemoryBudget::new(MAX_PEAK_REQUEST_BYTES);
    let tiny_err = run_vcs_merge_with_budget(
        base_s,
        ours_s,
        theirs_s,
        Some("design.fig"),
        Some(out4_s),
        false,
        &tiny_budget,
        &tiny_limits,
    )
    .expect_err("tiny max_peak_request_bytes limit must fail");
    assert!(
        matches!(
            tiny_err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "expected MAX_PEAK_REQUEST_BYTES LimitExceeded for tiny limits, got {tiny_err:?}"
    );
    assert_eq!(
        tiny_budget.current_bytes(),
        0,
        "tiny-limit failure must release all reservations"
    );
    assert!(!out4.exists(), "tiny-limit failure must not write output");
}

#[test]
fn retained_uncovered_bytes_charges_modeled_document_data() {
    let empty = AkDesignDocument::default();
    assert_eq!(document_retained_bytes(&empty), 0);
    assert_eq!(retained_uncovered_bytes(&empty, None), 0);

    let mut doc = build_base_document();
    let base_bytes = document_retained_bytes(&doc);
    assert!(
        base_bytes > 0,
        "modeled document must report non-zero bytes"
    );
    assert_eq!(retained_uncovered_bytes(&doc, None), base_bytes);

    let node_a = find_node_by_source_id_mut(&mut doc, "node-a");
    node_a.text = Some(TextData {
        content: "x".repeat(8192),
        ..TextData::default()
    });
    let with_text = document_retained_bytes(&doc);
    assert!(
        with_text >= base_bytes.saturating_add(8192),
        "text payload must increase modeled retained bytes: before={base_bytes}, after={with_text}"
    );
    assert_eq!(retained_uncovered_bytes(&doc, None), with_text);
}

#[test]
fn retained_bytes_charges_prop_refs_and_new_overrides() {
    let mut doc = build_base_document();
    let base_bytes = document_retained_bytes(&doc);

    find_node_by_source_id_mut(&mut doc, "node-a")
        .component_prop_refs
        .insert("k".repeat(128), "v".repeat(256));
    let after_props = document_retained_bytes(&doc);
    assert!(
        after_props >= base_bytes.saturating_add(128 + 256),
        "component_prop_refs must increase retained bytes: before={base_bytes}, after={after_props}"
    );

    let swap_id = NodeId::new("c".repeat(256));
    let swap_cap = swap_id.capacity();
    find_node_by_source_id_mut(&mut doc, "node-a")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "swap".to_owned(),
            value: OverrideValue::ComponentSwap(swap_id),
        });
    let after_swap = document_retained_bytes(&doc);
    assert!(
        after_swap >= after_props.saturating_add(swap_cap),
        "ComponentSwap must charge NodeId capacity: before={after_props}, after={after_swap}"
    );

    let paints = vec![Paint::default(); 8];
    let paints_bytes = paints.capacity() * std::mem::size_of::<Paint>();
    find_node_by_source_id_mut(&mut doc, "node-a")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "stroke".to_owned(),
            value: OverrideValue::StrokePaints(paints),
        });
    let after_strokes = document_retained_bytes(&doc);
    assert!(
        after_strokes >= after_swap.saturating_add(paints_bytes),
        "StrokePaints must charge Paint buffer: before={after_swap}, after={after_strokes}"
    );

    find_node_by_source_id_mut(&mut doc, "node-a")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "o".repeat(64),
            value: OverrideValue::Opacity(0.5),
        });
    let after_opacity = document_retained_bytes(&doc);
    assert!(
        after_opacity >= after_strokes.saturating_add(64),
        "Opacity override must charge target_path: before={after_strokes}, after={after_opacity}"
    );

    find_node_by_source_id_mut(&mut doc, "node-a")
        .instance_overrides
        .push(InstanceOverride {
            target_path: "s".repeat(64),
            value: OverrideValue::Size {
                width: 320.0,
                height: 180.0,
            },
        });
    let after_size = document_retained_bytes(&doc);
    assert!(
        after_size >= after_opacity.saturating_add(64),
        "Size override must charge target_path: before={after_opacity}, after={after_size}"
    );
    assert_eq!(retained_uncovered_bytes(&doc, None), after_size);
}
