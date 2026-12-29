use std::path::{Path, PathBuf};

use crate::JailedFs;
use crate::edit::{EditOp, FillValue};
use crate::ir::{AkDesignDocument, ColorRgba, NodeId, PaintKind, ParseMode};
use crate::lang::{AkDesignParser, parse_source};
use crate::limits::DesignLimits;
use crate::linker::{link_project_with_limits, load_project_graph};

use super::LivePatch;
use super::tests::{Target, TestEnv, oracle_check_with, rich_scene};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn usize(&mut self, bound: usize) -> usize {
        ((self.next_u64() >> 16) as usize) % bound
    }

    fn grid_coord(&mut self) -> f32 {
        let steps = (((self.next_u64() >> 16) % 2048) as i32) - 256;
        steps as f32 / 16.0
    }
}

fn collect_akdesign_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_akdesign_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("akdesign") {
            out.push(path);
        }
    }
}

fn load_akdesign_doc(path: &Path) -> Option<AkDesignDocument> {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.join("akdesign.toml").is_file() {
            let fs = JailedFs::new(dir).ok()?;
            let rel = path.strip_prefix(dir).ok()?.to_str()?;
            let parser = AkDesignParser;
            let graph = load_project_graph(&fs, &parser, rel, ParseMode::LosslessImport).ok()?;
            let linked = link_project_with_limits(graph, &DesignLimits::default()).ok()?;
            return Some(linked.document);
        }
        cur = dir.parent();
    }
    let src = std::fs::read_to_string(path).ok()?;
    let parsed = parse_source(
        &src,
        path.file_name().and_then(|s| s.to_str()),
        ParseMode::LosslessImport,
    )
    .ok()?;
    Some(parsed.document)
}

const PARSED_CLIPPED_AKDESIGN: &str = r#"
design "Clipped Live Sample" version=1 {
  artboard "Canvas" id="canvas" x=16 y=24 w=120 h=90 clip=true fill=#f8fafc {
    frame "GroupBox" id="group-box" x=8 y=8 w=52 h=44 fill=#e2e8f0 {
      rect "Tile" id="tile" x=6 y=6 w=18 h=14 fill=#ef4444
      ellipse "Dot" id="dot" x=28 y=10 w=14 h=14 fill=#3b82f6
    }
    frame "Panel" id="panel" x=68 y=12 w=40 h=32 opacity=0.6 fill=#10b981 {
      rect "Badge" id="badge" x=6 y=6 w=16 h=12 fill=#10b981
    }
  }
}
"#;

#[test]
fn live_randomised_edits_over_all_test_akdesign_files() {
    let env = TestEnv::new();
    let tests_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    collect_akdesign_files(&tests_dir, &mut files);
    files.sort();
    assert!(!files.is_empty(), "expected .akdesign files in tests/");

    let mut docs: Vec<(String, AkDesignDocument)> = Vec::new();
    let mut loaded_files = 0usize;
    for path in &files {
        if let Some(doc) = load_akdesign_doc(path) {
            loaded_files += 1;
            docs.push((path.display().to_string(), doc));
        }
    }
    assert!(
        loaded_files > 0,
        "expected at least one .akdesign doc to load"
    );
    let parsed_sample = parse_source(
        PARSED_CLIPPED_AKDESIGN,
        Some("clipped_sample.akdesign"),
        ParseMode::Strict,
    )
    .expect("parse sample")
    .document;
    docs.push(("parsed_clipped_sample".to_owned(), parsed_sample));
    let open_source = PARSED_CLIPPED_AKDESIGN
        .replace(" clip=true", "")
        .replace("x=68 y=12 w=40", "x=100 y=70 w=60");
    let open_sample = parse_source(
        &open_source,
        Some("open_sample.akdesign"),
        ParseMode::Strict,
    )
    .expect("parse open sample")
    .document;
    let open_idx = docs.len();
    docs.push(("parsed_open_sample".to_owned(), open_sample));
    docs.push(("synthetic_rich_origin_0".to_owned(), rich_scene([0.0, 0.0])));
    docs.push((
        "synthetic_rich_origin_offset".to_owned(),
        rich_scene([64.0, 96.0]),
    ));

    let mut rng = Rng(0x05EE_DA10_2026_u64);
    let mut applied_total = 0usize;
    let mut applied_from_files = 0usize;
    let mut applied_by_op = [0usize; 3];
    let mut rebuild_total = 0usize;
    let mut applied_open = [0usize; 3];

    for (doc_idx, (_label, doc)) in docs.iter().enumerate() {
        let is_file_doc = doc_idx < loaded_files;
        let mut targets: Vec<(String, bool)> = Vec::new();
        for page in &doc.pages {
            if !page.root_children.is_empty() {
                targets.push((page.id.as_str().to_owned(), true));
                for root_id in &page.root_children {
                    targets.push((root_id.as_str().to_owned(), false));
                }
            }
        }
        let node_ids: Vec<NodeId> = doc.nodes.keys().cloned().collect();
        if node_ids.is_empty() || targets.is_empty() {
            continue;
        }
        let edits_per_target = if is_file_doc { 8 } else { 14 };
        for (target_id, is_page) in targets {
            let target = if is_page {
                Target::Page(&target_id)
            } else {
                Target::Node(&target_id)
            };
            for _ in 0..edits_per_target {
                let node = node_ids[rng.usize(node_ids.len())].clone();
                let rec = &doc.nodes[&node];
                let (op, kind_idx) = match rng.usize(4) {
                    0 => (
                        EditOp::MoveNode {
                            node,
                            x: rng.grid_coord(),
                            y: rng.grid_coord(),
                        },
                        Some(0),
                    ),
                    1 => {
                        let opacity = (((rng.next_u64() >> 16) % 90) as f32 + 5.0) / 100.0;
                        (EditOp::SetOpacity { node, opacity }, Some(1))
                    }
                    2 => {
                        let idx = if rec.fills.is_empty() {
                            0
                        } else {
                            rng.usize(rec.fills.len())
                        };
                        let alpha = rec
                            .fills
                            .get(idx)
                            .and_then(|p| match p.kind {
                                PaintKind::Solid { color, .. } => Some(color.a),
                                _ => None,
                            })
                            .unwrap_or(1.0);
                        let color = ColorRgba::new(
                            (((rng.next_u64() >> 16) % 256) as f32) / 255.0,
                            (((rng.next_u64() >> 24) % 256) as f32) / 255.0,
                            (((rng.next_u64() >> 32) % 256) as f32) / 255.0,
                            alpha,
                        );
                        (
                            EditOp::SetFill {
                                node,
                                index: idx,
                                value: FillValue::Color(color),
                            },
                            Some(2),
                        )
                    }
                    _ => (
                        EditOp::ResizeNode {
                            node,
                            width: 42.0,
                            height: 24.0,
                        },
                        None,
                    ),
                };
                match oracle_check_with(&env, doc, None, target, &op) {
                    LivePatch::Applied { .. } => {
                        applied_total += 1;
                        if is_file_doc {
                            applied_from_files += 1;
                        }
                        if let Some(k) = kind_idx {
                            applied_by_op[k] += 1;
                            if doc_idx == open_idx {
                                applied_open[k] += 1;
                            }
                        }
                    }
                    LivePatch::NeedsFullRebuild(_) => {
                        rebuild_total += 1;
                    }
                }
            }
        }
    }

    eprintln!(
        "live_randomised: files={} loaded={} applied={} (from_files={}, move={}, opacity={}, fill={}) rebuild={}",
        files.len(),
        loaded_files,
        applied_total,
        applied_from_files,
        applied_by_op[0],
        applied_by_op[1],
        applied_by_op[2],
        rebuild_total
    );
    eprintln!("live_randomised: without a root clip {applied_open:?}");
    assert_eq!(applied_open[0], 0, "a move can change an open crop");
    assert!(applied_open[1] > 0 && applied_open[2] > 0);
    assert!(
        applied_total > 0,
        "expected Applied edits in randomised run"
    );
    assert!(
        applied_by_op[0] > 0,
        "expected Applied MoveNode in randomised run"
    );
    assert!(
        applied_by_op[1] > 0,
        "expected Applied SetOpacity in randomised run"
    );
    assert!(
        applied_by_op[2] > 0,
        "expected Applied SetFill in randomised run"
    );
}
