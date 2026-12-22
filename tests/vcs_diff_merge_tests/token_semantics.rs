//! Token `NumberSemantic` preservation across 3-way merge, link, baselines and sync-back.

use std::collections::BTreeMap;

use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{FileDigest, JailedFs, WorkspaceFs};
use akort_design::ir::{
    AkDesignDocument, ModuleKind, NumberSemantic, ParseMode, ParsedModule, SplitProject, UseDecl,
    VariableCollection, VariableDef, VariableType, VariableValue,
};
use akort_design::linker::{LinkedProject, MANIFEST_FILE, link_project, load_project_graph};
use akort_design::split_io::baselines::compute_legacy_baseline_digest_candidates;
use akort_design::split_io::{compute_baseline_digests, sync_back};
use akort_design::traits::{DesignFormatter, DesignParser};
use akort_design::vcs::{MergeResult, merge_scenes};
use tempfile::TempDir;

use crate::common::sample_base_document;

const RADIUS: Option<NumberSemantic> = Some(NumberSemantic::Radius);
const SIZE: Option<NumberSemantic> = Some(NumberSemantic::Size);
const SPACE: Option<NumberSemantic> = Some(NumberSemantic::Space);

const TOKENS_A: &str = "tokens/a.akdesign";
const TOKENS_B: &str = "tokens/b.akdesign";

/// JSON codec, so these tests do not depend on DSL syntax for token subtypes.
struct JsonCodec;

impl DesignParser for JsonCodec {
    fn parse(&self, source: &str, _mode: ParseMode) -> DesignResult<ParsedModule> {
        serde_json::from_str(source).map_err(|err| DesignError::Codec(err.to_string()))
    }
}

impl DesignFormatter for JsonCodec {
    fn format(&self, doc: &AkDesignDocument) -> String {
        serde_json::to_string(doc).expect("serialize document")
    }

    fn format_module(&self, module: &ParsedModule) -> DesignResult<String> {
        serde_json::to_string(module).map_err(|err| DesignError::Codec(err.to_string()))
    }

    fn assign_missing_ids(&self, _doc: &mut AkDesignDocument) {}
}

fn space_md(doc: &mut AkDesignDocument) -> &mut VariableDef {
    doc.collections
        .get_mut("Theme")
        .expect("Theme collection")
        .variables
        .get_mut("space.md")
        .expect("space.md token")
}

fn doc_with(semantic: Option<NumberSemantic>) -> AkDesignDocument {
    let mut doc = sample_base_document();
    space_md(&mut doc).semantic = semantic;
    doc
}

fn assert_clean(mut result: MergeResult, expected: Option<NumberSemantic>, case: &str) {
    assert!(
        result.conflicts.is_empty(),
        "{case}: {:?}",
        result.conflicts
    );
    assert_eq!(
        space_md(&mut result.document).semantic,
        expected,
        "{case}: merged semantic"
    );
}

#[test]
fn three_way_semantic_merge_is_conflict_free() {
    // (case, base, ours, theirs, expected)
    let cases = [
        ("ours adds", None, RADIUS, None, RADIUS),
        ("theirs adds", None, None, RADIUS, RADIUS),
        ("ours changes", SPACE, RADIUS, SPACE, RADIUS),
        ("theirs changes", SPACE, SPACE, RADIUS, RADIUS),
        ("ours missing", RADIUS, None, RADIUS, RADIUS),
        ("theirs missing", RADIUS, RADIUS, None, RADIUS),
        ("ours missing, theirs changes", SPACE, None, RADIUS, RADIUS),
        ("theirs missing, ours changes", SPACE, RADIUS, None, RADIUS),
        ("both add distinct", None, SPACE, RADIUS, SPACE),
        ("both add distinct, swapped", None, RADIUS, SPACE, RADIUS),
        ("both change distinct", SIZE, SPACE, RADIUS, SPACE),
        ("both change equal", SIZE, RADIUS, RADIUS, RADIUS),
        ("both drop", SIZE, None, None, None),
    ];
    for (case, base, ours, theirs, expected) in cases {
        let result = merge_scenes(&doc_with(base), &doc_with(ours), &doc_with(theirs))
            .unwrap_or_else(|err| panic!("{case}: {err}"));
        assert_clean(result, expected, case);
    }
}

#[test]
fn semantic_merge_keeps_concurrent_value_edit() {
    let base = doc_with(RADIUS);
    let ours = doc_with(SPACE);
    let mut theirs = doc_with(None);
    space_md(&mut theirs)
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Float(24.0));

    let mut result = merge_scenes(&base, &ours, &theirs).expect("merge");
    assert_eq!(
        space_md(&mut result.document).values_by_mode["dark"],
        VariableValue::Float(24.0)
    );
    assert_clean(result, SPACE, "value edit");
}

#[test]
fn retyped_token_drops_number_semantic() {
    let base = doc_with(RADIUS);
    let mut retyped = doc_with(None);
    let token = space_md(&mut retyped);
    token.var_type = VariableType::String;
    token.values_by_mode =
        BTreeMap::from([("dark".to_owned(), VariableValue::String("md".to_owned()))]);

    for (ours, theirs) in [(&retyped, &base), (&base, &retyped)] {
        let mut result = merge_scenes(&base, ours, theirs).expect("merge");
        assert_eq!(
            space_md(&mut result.document).var_type,
            VariableType::String
        );
        assert_clean(result, None, "retyped token");
    }
}

#[test]
fn both_sides_adding_token_or_collection_ignore_semantic_difference() {
    let mut no_token = doc_with(None);
    no_token.nodes.values_mut().for_each(|node| {
        node.variable_bindings.fields.clear();
    });
    let with_token = |semantic| {
        let mut doc = no_token.clone();
        space_md(&mut doc).semantic = semantic;
        doc
    };
    let mut base = no_token.clone();
    base.collections
        .get_mut("Theme")
        .expect("Theme collection")
        .variables
        .remove("space.md");

    for (ours, theirs, expected) in [(SPACE, RADIUS, SPACE), (None, RADIUS, RADIUS)] {
        let result =
            merge_scenes(&base, &with_token(ours), &with_token(theirs)).expect("token add merge");
        assert_clean(result, expected, "token added on both sides");
    }

    let with_extra = |semantic| {
        let mut doc = no_token.clone();
        let mut extra = doc.collections["Theme"].clone();
        extra.name = "Extra".to_owned();
        extra.variables.retain(|key, _| key == "space.md");
        extra
            .variables
            .get_mut("space.md")
            .expect("space.md token")
            .semantic = semantic;
        doc.collections.insert("Extra".to_owned(), extra);
        doc
    };
    for (ours, theirs, expected) in [(SPACE, RADIUS, SPACE), (None, RADIUS, RADIUS)] {
        let result = merge_scenes(&no_token, &with_extra(ours), &with_extra(theirs))
            .expect("collection add merge");
        assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
        assert_eq!(
            result.document.collections["Extra"].variables["space.md"].semantic,
            expected
        );
    }

    // Deleting an unreferenced collection beats a metadata-only edit without a conflict.
    let base = with_extra(None);
    let edited = with_extra(RADIUS);
    for (ours, theirs) in [(&no_token, &edited), (&edited, &no_token)] {
        let result = merge_scenes(&base, ours, theirs).expect("collection delete merge");
        assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
        assert!(!result.document.collections.contains_key("Extra"));
    }
}

#[test]
fn deleting_unreferenced_token_beats_semantic_only_edit_without_conflict() {
    let mut base = doc_with(None);
    base.nodes.values_mut().for_each(|node| {
        node.variable_bindings.fields.clear();
    });
    let mut edited = base.clone();
    space_md(&mut edited).semantic = RADIUS;
    let mut deleted = base.clone();
    deleted
        .collections
        .get_mut("Theme")
        .expect("Theme collection")
        .variables
        .remove("space.md");

    for (ours, theirs) in [(&edited, &deleted), (&deleted, &edited)] {
        let result = merge_scenes(&base, ours, theirs).expect("token delete merge");
        assert!(result.conflicts.is_empty(), "{:?}", result.conflicts);
        assert!(
            !result.document.collections["Theme"]
                .variables
                .contains_key("space.md")
        );
    }
}

#[test]
fn semantic_only_change_keeps_every_baseline_digest() {
    let plain = doc_with(None);
    let digests = compute_baseline_digests(&plain);
    let legacy = compute_legacy_baseline_digest_candidates(&plain);
    assert!(digests.variables.contains_key("Theme.space.md"));
    for semantic in [SPACE, RADIUS, SIZE] {
        let annotated = doc_with(semantic);
        assert_eq!(compute_baseline_digests(&annotated), digests);
        assert_eq!(
            compute_legacy_baseline_digest_candidates(&annotated),
            legacy
        );
    }

    // Control: a real value edit still changes the token digest.
    let mut edited = plain;
    space_md(&mut edited)
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Float(24.0));
    assert_ne!(
        compute_baseline_digests(&edited).variables["Theme.space.md"],
        digests.variables["Theme.space.md"]
    );
}

fn token_module(rel_path: &str, semantic: Option<NumberSemantic>, value: f32) -> ParsedModule {
    let mut doc = doc_with(semantic);
    space_md(&mut doc)
        .values_by_mode
        .insert("dark".to_owned(), VariableValue::Float(value));
    ParsedModule {
        kind: ModuleKind::Token,
        rel_path: rel_path.to_owned(),
        document: AkDesignDocument {
            collections: doc.collections,
            ..AkDesignDocument::default()
        },
        ..ParsedModule::default()
    }
}

/// Runs sync-back of `collections` over one local token module and returns its rewritten tokens,
/// or `None` when the plan leaves the module untouched.
fn sync_tokens(
    local: ParsedModule,
    collections: BTreeMap<String, VariableCollection>,
) -> Option<BTreeMap<String, VariableCollection>> {
    let project = SplitProject {
        modules: BTreeMap::from([(TOKENS_A.to_owned(), local)]),
        ..SplitProject::default()
    };
    let digests = BTreeMap::from([(
        TOKENS_A.to_owned(),
        FileDigest {
            len: 1,
            mtime_nanos: 1,
            sha256: "ab".repeat(32),
        },
    )]);
    let edited = AkDesignDocument {
        collections,
        ..AkDesignDocument::default()
    };
    let plan = sync_back(&edited, &project, &digests, &JsonCodec).expect("sync back");
    assert!(plan.deletes.is_empty());
    plan.writes
        .iter()
        .find(|write| write.rel_path == TOKENS_A)
        .map(|write| {
            let module: ParsedModule =
                serde_json::from_slice(&write.contents).expect("parse written module");
            module.document.collections
        })
}

#[test]
fn sync_back_from_fig_without_semantic_keeps_local_annotation() {
    let local = token_module(TOKENS_A, RADIUS, 16.0);

    let unchanged = token_module(TOKENS_A, None, 16.0).document.collections;
    assert!(
        sync_tokens(local.clone(), unchanged).is_none(),
        "a missing semantic alone must not rewrite the token module"
    );

    let edited = token_module(TOKENS_A, None, 24.0).document.collections;
    let written = sync_tokens(local.clone(), edited).expect("token module rewritten");
    let token = &written["Theme"].variables["space.md"];
    assert_eq!(token.semantic, RADIUS);
    assert_eq!(token.values_by_mode["dark"], VariableValue::Float(24.0));

    let explicit = token_module(TOKENS_A, SIZE, 16.0).document.collections;
    let written = sync_tokens(local.clone(), explicit).expect("token module rewritten");
    assert_eq!(written["Theme"].variables["space.md"].semantic, SIZE);

    // A token that is no longer a number does not inherit the number subtype.
    let mut retyped = token_module(TOKENS_A, None, 16.0).document.collections;
    let token = retyped
        .get_mut("Theme")
        .expect("Theme collection")
        .variables
        .get_mut("space.md")
        .expect("space.md token");
    token.var_type = VariableType::String;
    token.values_by_mode =
        BTreeMap::from([("dark".to_owned(), VariableValue::String("md".to_owned()))]);
    let written = sync_tokens(local, retyped).expect("token module rewritten");
    assert_eq!(written["Theme"].variables["space.md"].semantic, None);
}

/// Links `tokens/b` (entrypoint) after its dependency `tokens/a`; both declare `Theme.space.md`.
fn link_tokens(first: ParsedModule, mut second: ParsedModule) -> DesignResult<LinkedProject> {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    second.uses = vec![UseDecl {
        module_path: TOKENS_A.to_owned(),
        alias: "a".to_owned(),
        span: None,
    }];
    fs.write_atomic(MANIFEST_FILE, b"name = \"token-semantics\"\n")
        .expect("write manifest");
    for (path, module) in [(TOKENS_A, &first), (TOKENS_B, &second)] {
        let json = serde_json::to_vec(module).expect("serialize module");
        fs.write_atomic(path, &json).expect("write module");
    }
    link_project(load_project_graph(
        &fs,
        &JsonCodec,
        TOKENS_B,
        ParseMode::Strict,
    )?)
}

#[test]
fn link_merges_duplicate_tokens_without_clearing_or_conflicting_on_semantic() {
    for (first, second, expected) in [
        (RADIUS, None, RADIUS),
        (None, RADIUS, RADIUS),
        (SPACE, RADIUS, RADIUS),
    ] {
        let linked = link_tokens(
            token_module(TOKENS_A, first, 16.0),
            token_module(TOKENS_B, second, 16.0),
        )
        .expect("semantic-only difference links");
        assert_eq!(
            linked.document.collections["Theme"].variables["space.md"].semantic,
            expected
        );
    }

    let Err(err) = link_tokens(
        token_module(TOKENS_A, RADIUS, 16.0),
        token_module(TOKENS_B, RADIUS, 24.0),
    ) else {
        panic!("a real value redefinition must still be rejected");
    };
    assert!(
        err.to_string().contains("conflicting duplicate token"),
        "{err}"
    );
}
