use super::*;
use crate::ir::{AkDesignDocument, ImportDiagnostics, NodeId, NodeRecord};

fn preserved(node_id: &str, own_code: &str, guard: ReservationHandle) -> SharedPreservedFigData {
    let mut diagnostics = ImportDiagnostics::default();
    diagnostics.record("Shared", "shared loss", Some("1:1"));
    diagnostics.record("Shared", "shared loss", Some(node_id));
    diagnostics.record(own_code, "own loss", Some(node_id));
    let mut data = SharedPreservedFigData::with_budget_guard(PreservedFigData::default(), guard);
    data.set_import_diagnostics(diagnostics);
    data
}

fn assert_merged(merged: &SharedPreservedFigData) {
    let entries = merged.import_diagnostics().entries();
    let codes: Vec<&str> = entries.keys().map(String::as_str).collect();
    assert_eq!(codes, ["Left", "Right", "Shared"]);
    assert_eq!(entries["Shared"].count, 4);
    assert_eq!(entries["Shared"].sample_node_ids, ["1:1", "1:2", "1:3"]);
}

#[test]
fn merge_preserved_keeps_import_diagnostics_of_both_sides() {
    let limits = DesignLimits::default();
    let mut dst = preserved("1:2", "Left", ReservationHandle::empty());
    let incoming = preserved("1:3", "Right", ReservationHandle::empty());
    merge_preserved(&mut dst, incoming, None, &limits).unwrap();
    assert_merged(&dst);

    const OVERSIZED: usize = 1024 * 1024;
    let budget = RequestMemoryBudget::default();
    let guard = ReservationHandle::from(budget.try_reserve(OVERSIZED).unwrap());
    let mut dst = preserved("1:2", "Left", guard);
    let incoming = preserved("1:3", "Right", ReservationHandle::empty());
    merge_preserved(&mut dst, incoming, Some(&budget), &limits).unwrap();
    assert!(
        dst.budget_guard().reserved_bytes() < OVERSIZED,
        "an oversized guard must be rebuilt"
    );
    assert_merged(&dst);
}

#[cfg(unix)]
#[test]
fn image_assets_count_as_files_but_not_as_project_bytes() {
    struct MediaParser;
    impl DesignParser for MediaParser {
        fn parse(&self, _source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
            let mut document = AkDesignDocument::default();
            let node = NodeRecord {
                id: NodeId::new("media"),
                image_asset: Some("assets/big.PNG".to_owned()),
                fills: vec![Paint {
                    kind: PaintKind::Video {
                        video_hash: "assets/clip.mp4".to_owned(),
                        poster_hash: None,
                    },
                    ..Paint::default()
                }],
                ..NodeRecord::default()
            };
            document.nodes.insert(node.id.clone(), node);
            Ok(ParsedModule {
                document,
                ..ParsedModule::default()
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    let image = vec![7_u8; 4096];
    let files: [(&str, &[u8]); 3] = [
        ("app.akdesign", b"x"),
        ("assets/big.PNG", &image),
        ("assets/clip.mp4", b"0123456789"),
    ];
    for (rel_path, bytes) in files {
        std::fs::write(dir.path().join(rel_path), bytes).unwrap();
    }
    let fs = crate::fs::JailedFs::new(dir.path()).unwrap();
    let load = |max_project_total_bytes: usize, max_project_files: usize| {
        let limits = DesignLimits {
            max_project_total_bytes,
            max_project_files,
            ..DesignLimits::default()
        };
        let mode = ParseMode::LosslessImport;
        let entry = "app.akdesign";
        load_project_graph_with_limits(&fs, &MediaParser, entry, mode, None, &limits, None)
    };
    let limit_of = |result: DesignResult<ProjectGraph>| match result {
        Err(DesignError::LimitExceeded { limit, .. }) => limit,
        other => panic!("{other:?}"),
    };

    let graph = load(11, 3).unwrap();
    assert_eq!((graph.total_files, graph.total_bytes), (3, 11));
    assert_eq!(graph.asset_digests["assets/big.PNG"], sha256_hex(&image));
    assert_eq!(limit_of(load(10, 3)), "MAX_PROJECT_TOTAL_BYTES");
    assert_eq!(limit_of(load(11, 2)), "MAX_PROJECT_FILES");
}
