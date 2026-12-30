#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use tempfile::TempDir;

use super::*;
use crate::engine::{DesignEngine, DesignEngineConfig};
use crate::fs::{DirEntryMeta, FileDigest, FileSection, JailedFs, WorkspaceFs};
use crate::ir::{CapabilityDiagnostic, ParseMode, ThemeOverlay, VariableValue};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LoadedManifest, ProjectGraph, sha256_hex};

use crate::engine::cache::{cache_diag_rel_path, cache_rel_path};

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, bytes).unwrap();
}

fn empty_graph() -> ProjectGraph {
    ProjectGraph {
        manifest: LoadedManifest {
            manifest: Default::default(),
            max_artboards_per_screen: 1,
            require_tokens: false,
            manifest_path: None,
            manifest_sha256: None,
            is_single_file: true,
        },
        entrypoint: "app.akdesign".to_owned(),
        modules: BTreeMap::new(),
        topo_order: Vec::new(),
        preservation: None,
        sidecar_digests: BTreeMap::new(),
        asset_digests: BTreeMap::new(),
        total_files: 0,
        total_bytes: 0,
        older_texts: Default::default(),
    }
}

struct SpyFs {
    inner: JailedFs,
    calls: Mutex<Vec<String>>,
}

impl SpyFs {
    fn new(inner: JailedFs) -> Self {
        Self {
            inner,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, call: &str) {
        self.calls.lock().unwrap().push(call.to_owned());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl WorkspaceFs for SpyFs {
    fn root_display(&self) -> String {
        self.record("root_display");
        self.inner.root_display()
    }

    fn read_bytes(&self, rel_path: &str, max_bytes: usize) -> DesignResult<Vec<u8>> {
        self.record(&format!("read_bytes:{rel_path}:{max_bytes}"));
        self.inner.read_bytes(rel_path, max_bytes)
    }

    fn read_bytes_fixed_cap(&self, rel_path: &str, cap: usize) -> DesignResult<Vec<u8>> {
        self.record(&format!("read_bytes_fixed_cap:{rel_path}:{cap}"));
        self.inner.read_bytes_fixed_cap(rel_path, cap)
    }

    fn read_to_string(&self, rel_path: &str, max_bytes: usize) -> DesignResult<String> {
        self.record(&format!("read_to_string:{rel_path}:{max_bytes}"));
        self.inner.read_to_string(rel_path, max_bytes)
    }

    fn exists(&self, rel_path: &str) -> DesignResult<bool> {
        self.record(&format!("exists:{rel_path}"));
        self.inner.exists(rel_path)
    }

    fn list_dir(&self, rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
        self.record(&format!("list_dir:{rel_path}"));
        self.inner.list_dir(rel_path)
    }

    fn list_dir_with_limit(
        &self,
        rel_path: &str,
        max_entries: usize,
    ) -> DesignResult<Vec<DirEntryMeta>> {
        self.record(&format!("list_dir_with_limit:{rel_path}:{max_entries}"));
        self.inner.list_dir_with_limit(rel_path, max_entries)
    }

    fn open_stream(&self, rel_path: &str) -> DesignResult<Option<FileSection>> {
        self.record(&format!("open_stream:{rel_path}"));
        self.inner.open_stream(rel_path)
    }

    fn write_atomic(&self, rel_path: &str, contents: &[u8]) -> DesignResult<()> {
        self.record(&format!("write_atomic:{rel_path}"));
        self.inner.write_atomic(rel_path, contents)
    }

    fn stat_digest(&self, rel_path: &str) -> DesignResult<FileDigest> {
        self.record(&format!("stat_digest:{rel_path}"));
        self.inner.stat_digest(rel_path)
    }

    fn stat_digest_with_limit(&self, rel_path: &str, max_bytes: usize) -> DesignResult<FileDigest> {
        self.record(&format!("stat_digest_with_limit:{rel_path}:{max_bytes}"));
        self.inner.stat_digest_with_limit(rel_path, max_bytes)
    }
}

#[test]
fn traced_fs_overrides_every_workspace_fs_method_without_default_fallback() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "a.txt", b"alpha");
    write_file(dir.path(), "b.txt", b"beta");
    write_file(dir.path(), "c.txt", b"gamma");
    write_file(dir.path(), "d.txt", b"delta");
    write_file(dir.path(), "e.txt", b"epsilon");
    write_file(dir.path(), "dir1/x.txt", b"x");
    write_file(dir.path(), "dir2/y.txt", b"y");
    write_file(dir.path(), "stream.bin", b"streamed");

    let spy = SpyFs::new(JailedFs::new(dir.path()).unwrap());
    let traced = TracedFs::with_dir_cap(&spy, 64);

    let _ = traced.root_display();
    assert_eq!(traced.read_bytes("a.txt", 32).unwrap(), b"alpha");
    assert_eq!(traced.read_bytes_fixed_cap("b.txt", 32).unwrap(), b"beta");
    assert_eq!(traced.read_to_string("c.txt", 32).unwrap(), "gamma");
    assert!(traced.exists("a.txt").unwrap());
    assert!(!traced.exists("absent.txt").unwrap());
    assert_eq!(traced.list_dir("dir1").unwrap().len(), 1);
    assert_eq!(traced.list_dir_with_limit("dir2", 12).unwrap().len(), 1);
    assert!(traced.open_stream("stream.bin").unwrap().is_some());
    assert_eq!(traced.stat_digest("d.txt").unwrap().len, 5);
    assert_eq!(traced.stat_digest_with_limit("e.txt", 32).unwrap().len, 7);

    assert_eq!(
        spy.calls(),
        vec![
            "root_display",
            "read_bytes:a.txt:32",
            "read_bytes_fixed_cap:b.txt:32",
            "read_to_string:c.txt:32",
            "exists:a.txt",
            "exists:absent.txt",
            "list_dir:dir1",
            "list_dir_with_limit:dir2:12",
            "open_stream:stream.bin",
            "stat_digest:d.txt",
            "stat_digest_with_limit:e.txt:32",
        ]
    );

    let mut graph = empty_graph();
    graph
        .asset_digests
        .insert("stream.bin".to_owned(), sha256_hex(b"streamed"));
    let deps = traced.finish_reported(&graph).expect("all reads logged");
    let jailed = JailedFs::new(dir.path()).unwrap();
    assert_eq!(first_change(&jailed, &deps).unwrap(), None);

    let dir1 = deps.iter().find(|d| d.path == "dir1").unwrap();
    assert!(matches!(
        dir1.state,
        DependencyState::Listing { cap: 64, .. }
    ));
    let dir2 = deps.iter().find(|d| d.path == "dir2").unwrap();
    assert!(matches!(
        dir2.state,
        DependencyState::Listing { cap: 12, .. }
    ));

    // write_atomic delegates directly and marks the trace incomplete.
    let spy_write = SpyFs::new(JailedFs::new(dir.path()).unwrap());
    let traced_write = TracedFs::with_dir_cap(&spy_write, HARD_MAX_PROJECT_FILES);
    traced_write.write_atomic("written.txt", b"ok").unwrap();
    assert_eq!(spy_write.calls(), vec!["write_atomic:written.txt"]);
    let err = traced_write.finish_reported(&empty_graph()).unwrap_err();
    assert!(err.reason.contains("write_atomic"), "{err}");
}

#[test]
fn traced_fs_hashes_read_bytes_once_and_rejects_unlogged_or_conflicting_reads() {
    struct OnceFs {
        reads: Mutex<usize>,
        payload: Vec<u8>,
    }

    impl WorkspaceFs for OnceFs {
        fn root_display(&self) -> String {
            "once".to_owned()
        }
        fn read_bytes(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<Vec<u8>> {
            let mut n = self.reads.lock().unwrap();
            *n += 1;
            assert_eq!(*n, 1, "must not read a second time");
            Ok(self.payload.clone())
        }
        fn read_to_string(&self, _rel_path: &str, _max_bytes: usize) -> DesignResult<String> {
            unreachable!()
        }
        fn exists(&self, _rel_path: &str) -> DesignResult<bool> {
            unreachable!()
        }
        fn list_dir(&self, _rel_path: &str) -> DesignResult<Vec<DirEntryMeta>> {
            unreachable!()
        }
        fn write_atomic(&self, _rel_path: &str, _contents: &[u8]) -> DesignResult<()> {
            unreachable!()
        }
        fn stat_digest(&self, _rel_path: &str) -> DesignResult<FileDigest> {
            panic!("must not call stat_digest to hash bytes already read");
        }
    }

    let once = OnceFs {
        reads: Mutex::new(0),
        payload: b"exact-bytes".to_vec(),
    };
    let traced = TracedFs::with_dir_cap(&once, HARD_MAX_PROJECT_FILES);
    let got = traced.read_bytes("one.txt", 64).unwrap();
    assert_eq!(got, b"exact-bytes");
    let deps = traced.finish_reported(&empty_graph()).unwrap();
    assert_eq!(
        deps,
        vec![Dependency {
            path: "one.txt".to_owned(),
            state: DependencyState::Content {
                len: 11,
                sha256: sha256_hex(b"exact-bytes"),
            },
        }]
    );

    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "untracked.bin", b"secret");
    let jailed = JailedFs::new(dir.path()).unwrap();

    // Unlogged open_stream -> finish_reported() returns Err with a reason.
    let traced = TracedFs::with_dir_cap(&jailed, HARD_MAX_PROJECT_FILES);
    assert!(traced.open_stream("untracked.bin").unwrap().is_some());
    let err = traced.finish_reported(&empty_graph()).unwrap_err();
    assert!(err.reason.contains("untracked.bin"), "{err}");

    // Conflicting observations on the same path -> finish_reported() returns Err with a reason.
    let traced = TracedFs::with_dir_cap(&jailed, HARD_MAX_PROJECT_FILES);
    assert_eq!(traced.read_bytes("untracked.bin", 64).unwrap(), b"secret");
    write_file(dir.path(), "untracked.bin", b"edited");
    assert_eq!(traced.read_bytes("untracked.bin", 64).unwrap(), b"edited");
    let err = traced.finish_reported(&empty_graph()).unwrap_err();
    assert!(err.reason.contains("untracked.bin"), "{err}");

    // Non-NotFound error during traced read -> finish_reported() returns Err with a reason.
    let traced = TracedFs::with_dir_cap(&jailed, HARD_MAX_PROJECT_FILES);
    assert!(traced.read_bytes("untracked.bin", 2).is_err());
    let err = traced.finish_reported(&empty_graph()).unwrap_err();
    assert!(err.reason.contains("untracked.bin"), "{err}");
}

#[test]
fn first_change_checks_exists_content_and_listing_with_original_limit() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "data.txt", b"hello");
    write_file(dir.path(), "items/a.txt", b"1");
    write_file(dir.path(), "items/b.txt", b"2");
    write_file(dir.path(), "wide/1.txt", b"1");
    write_file(dir.path(), "wide/2.txt", b"2");
    write_file(dir.path(), "wide/3.txt", b"3");

    let jailed = JailedFs::new(dir.path()).unwrap();
    let traced = TracedFs::with_dir_cap(&jailed, HARD_MAX_PROJECT_FILES);
    assert!(!traced.exists("missing.txt").unwrap());
    assert!(traced.exists("items").unwrap());
    let _ = traced.read_bytes("data.txt", 32).unwrap();
    let _ = traced.list_dir_with_limit("items", 2).unwrap();
    let _ = traced.list_dir_with_limit("wide", 10).unwrap();
    let deps = traced.finish_reported(&empty_graph()).unwrap();

    // A jail whose default max_project_files is 2 still passes `wide` (3 files) via its recorded cap 10.
    let tight_limits = DesignLimits {
        max_project_files: 2,
        ..DesignLimits::default()
    };
    let tight_fs = JailedFs::new_with_limits(dir.path(), tight_limits).unwrap();
    assert_eq!(first_change(&tight_fs, &deps).unwrap(), None);

    // Absent file appears -> stale.
    write_file(dir.path(), "missing.txt", b"now here");
    assert_eq!(
        first_change(&tight_fs, &deps).unwrap().as_deref(),
        Some("missing.txt")
    );
    fs::remove_file(dir.path().join("missing.txt")).unwrap();
    assert_eq!(first_change(&tight_fs, &deps).unwrap(), None);

    // Same-length overwrite in place -> stale.
    write_file(dir.path(), "data.txt", b"HELLO");
    assert_eq!(
        first_change(&tight_fs, &deps).unwrap().as_deref(),
        Some("data.txt")
    );
    // Size change -> stale.
    write_file(dir.path(), "data.txt", b"hello world");
    assert_eq!(
        first_change(&tight_fs, &deps).unwrap().as_deref(),
        Some("data.txt")
    );
    write_file(dir.path(), "data.txt", b"hello");
    assert_eq!(first_change(&tight_fs, &deps).unwrap(), None);

    // Listing cap exceeded on `items` (cap 2 -> 3 files) -> stale.
    write_file(dir.path(), "items/c.txt", b"3");
    assert_eq!(
        first_change(&tight_fs, &deps).unwrap().as_deref(),
        Some("items")
    );
    fs::remove_file(dir.path().join("items/c.txt")).unwrap();

    // File replaced by directory of the same name -> `/` suffix makes listing digest differ.
    fs::remove_file(dir.path().join("items/b.txt")).unwrap();
    fs::create_dir(dir.path().join("items/b.txt")).unwrap();
    assert_eq!(
        first_change(&tight_fs, &deps).unwrap().as_deref(),
        Some("items")
    );
    fs::remove_dir(dir.path().join("items/b.txt")).unwrap();
    write_file(dir.path(), "items/b.txt", b"2");
    assert_eq!(first_change(&tight_fs, &deps).unwrap(), None);
}

#[test]
fn traced_split_project_and_root_gitignore_do_not_invalidate() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "akdesign.toml", b"name = \"demo\"\n");
    write_file(
        dir.path(),
        "tokens/colors.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color primary = #3366ff\n}\n",
    );
    write_file(
        dir.path(),
        "pages/home.akdesign",
        concat!(
            "use \"tokens/colors.akdesign\" as colors\n",
            "page \"Home\" id=\"page_home\" {\n",
            "  frame \"Root\" id=\"root_1\" x=0 y=0 w=100 h=100 fill=$colors.primary {\n",
            "    image \"assets/logo.png\" id=\"pic_1\" x=0 y=0 w=10 h=10\n",
            "  }\n",
            "}\n"
        )
        .as_bytes(),
    );
    write_file(dir.path(), "assets/logo.png", b"\x89PNG\r\n\x1a\nfake");

    let engine = DesignEngine::new(dir.path()).unwrap();
    let (linked_traced, deps) = engine
        .with_peeked_read_fence(|peeked| {
            let (linked, traced) = engine.load_and_link_traced(
                "akdesign.toml",
                ParseMode::LosslessImport,
                None,
                peeked,
            )?;
            let plain = engine.load_and_link_with_peeked(
                "akdesign.toml",
                ParseMode::LosslessImport,
                None,
                peeked,
            )?;
            assert_eq!(linked.document, plain.document);
            Ok((linked, traced.expect("complete trace")))
        })
        .unwrap();
    assert!(
        linked_traced
            .document
            .nodes
            .contains_key(&crate::ir::NodeId::new("root_1"))
    );
    assert_eq!(first_change(engine.fs(), &deps).unwrap(), None);

    // Creating or editing the root .gitignore or an unrelated root output must not invalidate.
    write_file(dir.path(), ".gitignore", b".akort/\n");
    assert_eq!(first_change(engine.fs(), &deps).unwrap(), None);
    write_file(dir.path(), ".gitignore", b".akort/\nout.png\n");
    assert_eq!(first_change(engine.fs(), &deps).unwrap(), None);
    write_file(dir.path(), "out.png", b"unrelated output");
    assert_eq!(first_change(engine.fs(), &deps).unwrap(), None);

    // Appearing absent directory `components/` invalidates.
    write_file(
        dir.path(),
        "components/card.akdesign",
        b"component \"C\" id=\"c1\" w=10 h=10 {}\n",
    );
    assert_eq!(
        first_change(engine.fs(), &deps).unwrap().as_deref(),
        Some("components")
    );
    fs::remove_dir_all(dir.path().join("components")).unwrap();
    assert_eq!(first_change(engine.fs(), &deps).unwrap(), None);

    // Editing a streamed image asset invalidates.
    write_file(dir.path(), "assets/logo.png", b"\x89PNG\r\n\x1a\nFAKE");
    assert_eq!(
        first_change(engine.fs(), &deps).unwrap().as_deref(),
        Some("assets/logo.png")
    );
    write_file(dir.path(), "assets/logo.png", b"\x89PNG\r\n\x1a\nfake");
    assert_eq!(first_change(engine.fs(), &deps).unwrap(), None);

    // Adding a module in `pages/` invalidates.
    write_file(
        dir.path(),
        "pages/other.akdesign",
        b"page \"P\" id=\"p2\" {}\n",
    );
    assert_eq!(
        first_change(engine.fs(), &deps).unwrap().as_deref(),
        Some("pages")
    );
}

#[test]
fn canonical_compile_first_cold_run_matches_second_uncached_run_and_tracks_sidecar_and_theme() {
    let dir = TempDir::new().unwrap();
    // Lower manifest limit than engine config so ManifestLimitsRaised is appended.
    write_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"canonical\"\n\n[limits]\nmax_nodes = 100\n",
    );
    write_file(
        dir.path(),
        "tokens/colors.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #112233\n}\n",
    );
    // Node without `id` triggers IdMissing; hanging-punctuation triggers a compile diagnostic written to .diag.json.
    write_file(
        dir.path(),
        "pages/main.akdesign",
        concat!(
            "use \"tokens/colors.akdesign\" as colors\n",
            "page \"Main\" id=\"page_main\" {\n",
            "  frame \"Card\" w=200 h=100 fill=$colors.bg {\n",
            "    text \"Note\" id=\"txt_1\" x=8 y=8 w=180 h=24 hanging-punctuation=true content=\"Hi\"\n",
            "  }\n",
            "}\n"
        )
        .as_bytes(),
    );
    write_file(
        dir.path(),
        "theme_override.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #445566\n}\n",
    );

    let config = DesignEngineConfig {
        limits: DesignLimits {
            max_nodes: DesignLimits::default().max_nodes + 1,
            ..DesignLimits::default()
        },
        ..DesignEngineConfig::default()
    };
    let engine = DesignEngine::with_config(dir.path(), config).unwrap();
    let overlay = ThemeOverlay {
        theme_file: Some("theme_override.akdesign".to_owned()),
        ..ThemeOverlay::default()
    };

    // First cold run: compile miss, yet canonical_compile must be immediately storable and match run 2.
    let (compiled_cold, canonical, cache_key) = engine
        .with_peeked_read_fence(|peeked| {
            let budget = RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let (compiled, origin) = engine.compile_fig_artifact_traced(
                "akdesign.toml",
                Some(&overlay),
                None,
                &budget,
                peeked,
            )?;
            let origin = origin.expect("complete origin");
            let cache_key = origin.cache_key.clone();
            let section =
                engine.open_compiled_fig_section(&compiled.artifact, &peeked.effective_limits)?;
            let section_digest = section.digest()?;
            assert_eq!(section_digest.sha256, compiled.artifact.sha256);
            let canonical = engine.canonical_compile(
                origin,
                &compiled.artifact,
                &budget,
                &peeked.effective_limits,
            )?;
            Ok((compiled, canonical, cache_key))
        })
        .unwrap();

    assert!(!compiled_cold.artifact.cache_hit);
    assert!(canonical.artifact.cache_hit);
    assert_eq!(canonical.artifact.sha256, compiled_cold.artifact.sha256);
    assert!(!canonical.sources.is_empty());

    // Verify diagnostic order: sidecar diagnostics first, then IdMissing, then ManifestLimitsRaised.
    let codes: Vec<&str> = canonical
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect();
    let hang_pos = codes
        .iter()
        .position(|&c| c == "HangingPunctuationNotLaidOut")
        .expect("sidecar diagnostic present");
    let id_pos = codes
        .iter()
        .position(|&c| c == "IdMissing")
        .expect("id_diagnostics present");
    let limit_pos = codes
        .iter()
        .position(|&c| c == "ManifestLimitsRaised")
        .expect("raised_limits present");
    assert!(hang_pos < id_pos && id_pos < limit_pos, "{codes:?}");

    // Second uncached run (compile hit) must match canonical_compile identically.
    let compiled_warm = engine
        .with_peeked_read_fence(|peeked| {
            let budget = RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            engine.compile_fig_artifact_with_peeked(
                "akdesign.toml",
                Some(&overlay),
                None,
                &budget,
                peeked,
            )
        })
        .unwrap();
    assert_eq!(canonical.artifact, compiled_warm.artifact);
    assert_eq!(canonical.diagnostics, compiled_warm.diagnostics);

    // First cold run is valid right away, and root .gitignore does not invalidate it.
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies).unwrap(),
        None
    );
    write_file(dir.path(), ".gitignore", b".akort/\n");
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies).unwrap(),
        None
    );

    // Changing theme file invalidates.
    write_file(
        dir.path(),
        "theme_override.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #778899\n}\n",
    );
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies)
            .unwrap()
            .as_deref(),
        Some("theme_override.akdesign")
    );
    write_file(
        dir.path(),
        "theme_override.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #445566\n}\n",
    );
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies).unwrap(),
        None
    );

    // Deleting or damaging .diag.json invalidates.
    let diag_rel = cache_diag_rel_path(&cache_key);
    let saved_diag = fs::read(dir.path().join(&diag_rel)).unwrap();
    fs::remove_file(dir.path().join(&diag_rel)).unwrap();
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies)
            .unwrap()
            .as_deref(),
        Some(diag_rel.as_str())
    );
    write_file(dir.path(), &diag_rel, b"{not valid json");
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies)
            .unwrap()
            .as_deref(),
        Some(diag_rel.as_str())
    );

    // canonical_compile on a damaged sidecar reports CompileCacheDiagnosticsCorrupt before appended diagnostics.
    let corrupt_canonical = engine
        .with_peeked_read_fence(|peeked| {
            let budget = RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let (compiled, origin) = engine.compile_fig_artifact_traced(
                "akdesign.toml",
                Some(&overlay),
                None,
                &budget,
                peeked,
            )?;
            let origin = origin.expect("complete origin");
            engine.canonical_compile(
                origin,
                &compiled.artifact,
                &budget,
                &peeked.effective_limits,
            )
        })
        .unwrap();
    let corrupt_codes: Vec<&str> = corrupt_canonical
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect();
    assert_eq!(
        corrupt_codes,
        vec![
            "CompileCacheDiagnosticsCorrupt",
            "IdMissing",
            "IdInvalid",
            "ManifestLimitsRaised"
        ]
    );

    // Restoring .diag.json and replacing .fig invalidates on the .fig path.
    write_file(dir.path(), &diag_rel, &saved_diag);
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies).unwrap(),
        None
    );
    let fig_rel = cache_rel_path(&cache_key);
    write_file(dir.path(), &fig_rel, b"tampered-fig");
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies)
            .unwrap()
            .as_deref(),
        Some(fig_rel.as_str())
    );
}

#[test]
fn canonical_compile_tracks_absent_diag_sidecar_and_fig_load_tracks_source_and_theme() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "clean.akdesign",
        concat!(
            "tokens \"Theme\" modes=[light] {\n  color bg = #112233\n}\n",
            "page \"P\" id=\"p1\" {\n",
            "  frame \"F\" id=\"f1\" x=0 y=0 w=40 h=40 fill=$Theme.bg {}\n",
            "}\n"
        )
        .as_bytes(),
    );
    write_file(
        dir.path(),
        "dark.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #223344\n}\n",
    );

    let engine = DesignEngine::new(dir.path()).unwrap();
    let (canonical, cache_key) = engine
        .with_peeked_read_fence(|peeked| {
            let budget = RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let (compiled, origin) = engine.compile_fig_artifact_traced(
                "clean.akdesign",
                None,
                None,
                &budget,
                peeked,
            )?;
            let origin = origin.expect("complete origin");
            let cache_key = origin.cache_key.clone();
            let _section =
                engine.open_compiled_fig_section(&compiled.artifact, &peeked.effective_limits)?;
            let canonical = engine.canonical_compile(
                origin,
                &compiled.artifact,
                &budget,
                &peeked.effective_limits,
            )?;
            Ok((canonical, cache_key))
        })
        .unwrap();

    // Absent .diag.json is recorded as Exists(false); creating it invalidates.
    let diag_rel = cache_diag_rel_path(&cache_key);
    assert!(!dir.path().join(&diag_rel).exists());
    assert!(canonical.diagnostics.is_empty());
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies).unwrap(),
        None
    );
    let extra = serde_json::to_vec(&vec![CapabilityDiagnostic {
        code: "Injected".to_owned(),
        node_id: None,
        message: "appeared".to_owned(),
    }])
    .unwrap();
    write_file(dir.path(), &diag_rel, &extra);
    assert_eq!(
        first_change(engine.fs(), &canonical.dependencies)
            .unwrap()
            .as_deref(),
        Some(diag_rel.as_str())
    );

    // Copy compiled .fig to workspace root and test load_fig_for_render_traced + DirectRenderInputs.
    let compiled_fig_bytes = fs::read(dir.path().join(&canonical.artifact.path)).unwrap();
    write_file(dir.path(), "source.fig", &compiled_fig_bytes);
    let overlay = ThemeOverlay {
        theme_file: Some("dark.akdesign".to_owned()),
        token_overrides: BTreeMap::from([(
            "Theme.bg".to_owned(),
            VariableValue::Color(crate::ir::ColorRgba::new(0.2, 0.3, 0.4, 1.0)),
        )]),
        ..ThemeOverlay::default()
    };

    // Verify load_fig_for_render_traced exposes container section and dependencies.
    let loaded = engine
        .tx
        .with_read_lock(|| {
            let peeked = engine.peek_manifest_under_fence()?;
            let budget = RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            engine.load_fig_for_render_traced(
                "source.fig",
                Some(&overlay),
                RenderScope::for_targets(None, false, Some(1.0)),
                &budget,
                &peeked,
            )
        })
        .unwrap();
    assert_eq!(
        loaded.section.digest().unwrap().sha256,
        loaded.artifact.sha256
    );
    let paths: Vec<&str> = loaded
        .dependencies
        .iter()
        .map(|d| d.path.as_str())
        .collect();
    // The theme may not get a twin with the other extension.
    assert_eq!(paths, ["dark.akd", "dark.akdesign", "source.fig"]);
    assert_eq!(loaded.dependencies[0].state, DependencyState::Exists(false));
    assert_eq!(
        first_change(engine.fs(), &loaded.dependencies).unwrap(),
        None
    );

    // Root .gitignore does not invalidate .fig render dependencies.
    write_file(dir.path(), ".gitignore", b".akort/\n");
    assert_eq!(
        first_change(engine.fs(), &loaded.dependencies).unwrap(),
        None
    );

    // Theme change invalidates.
    write_file(
        dir.path(),
        "dark.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #998877\n}\n",
    );
    assert_eq!(
        first_change(engine.fs(), &loaded.dependencies)
            .unwrap()
            .as_deref(),
        Some("dark.akdesign")
    );
    write_file(
        dir.path(),
        "dark.akdesign",
        b"tokens \"Theme\" modes=[light] {\n  color bg = #223344\n}\n",
    );
    assert_eq!(
        first_change(engine.fs(), &loaded.dependencies).unwrap(),
        None
    );

    // Source .fig change invalidates.
    let mut mutated_fig = compiled_fig_bytes;
    mutated_fig.push(0);
    write_file(dir.path(), "source.fig", &mutated_fig);
    assert_eq!(
        first_change(engine.fs(), &loaded.dependencies)
            .unwrap()
            .as_deref(),
        Some("source.fig")
    );
}
