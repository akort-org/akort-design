use std::collections::BTreeSet;

use super::*;
use crate::engine::cache::compute_invalidation_closure;
use crate::engine::{DesignEngine, resolve_target_node_id};
use crate::error::DesignError;
use crate::ir::{AssetStore, OccurrenceId, ParseMode};
use crate::kiwi::convert::{FigImportSource, compile_fig, import_fig, import_fig_for_render};
use crate::kiwi::render_scan::RenderScope;
use crate::lang::{AkDesignFormatter, AkDesignParser};
use crate::limits::RequestMemoryBudget;
use crate::linker::{link_project, load_project_graph};
use crate::raster::resolve_standalone_target;
use crate::split_io::baselines::{
    LegacyDigestMatcher, compute_baseline_digests, compute_legacy_baseline_digest_candidates,
};
use crate::split_io::{serialize_fig_envelope_sidecar, split_import};
use crate::vcs::merge_scenes;

const BODY: &str = r##"design "D" version=1 {
  tokens "T" modes=[light, dark] {
    color ink = #ff0000 dark=#00ff00
    space pad = 12
  }
  page "Library" id="lib" {
    component "Chip" id="chip" w=hug h=hug layout=row p=$pad {
      rect "Dot" id="chip.dot" w=30 h=10 fill=$ink
      text "Label" id="chip.label"
    }
    component "Card" id="card" w=200 h=hug layout=column gap=8 p=5 {
      instance id="card.a" component="chip"
      instance id="card.b" component="chip" w=fill
    }
  }
  page "Screens" id="screens" {
    artboard "One" id="one" w=300 h=200 layout=column gap=4 {
      mode "T" = "dark"
      frame "Row" id="one.row" w=fill h=hug layout=row {
        rect "R" id="one.r" w=fill h=10 fill=$ink
        instance id="one.card" component="card"
      }
    }
    artboard "Two" id="two" w=300 h=200 {
      instance id="two.chip" component="chip" x=20 y=30
      instance id="two.card" component="card" x=20 y=90
    }
    artboard "Plain" id="plain" w=100 h=100 {
      text "Words" id="plain.t" x=5 y=5
      rect "Box" id="plain.r" x=5 y=40 w=20 h=20 fill=#0000ff
    }
  }
}
"##;

fn document() -> AkDesignDocument {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.akdesign"), BODY).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let mode = ParseMode::LosslessImport;
    let graph = load_project_graph(engine.fs(), &AkDesignParser::new(), "doc.akdesign", mode);
    link_project(graph.expect("graph")).expect("link").document
}

fn fig_bytes(doc: &AkDesignDocument) -> Vec<u8> {
    compile_fig(doc, &AssetStore::new(), None).expect("compile")
}

fn view(doc: &AkDesignDocument, targets: Option<&[&str]>) -> ResolvedView {
    let limits = DesignLimits::default();
    resolve_scoped_view(doc, None, None, &CosmicTextShaper::new(), &limits, targets)
        .expect("resolve")
}

fn is_under(occ: &OccurrenceId, root: &str) -> bool {
    let rest = occ.as_str().strip_prefix(root);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Every entry of `scoped` must be the entry of `whole`, and nothing under `roots` may be missing.
fn assert_part_of(whole: &ResolvedView, scoped: &ResolvedView, roots: &[&str], context: &str) {
    macro_rules! same_part {
        ($($map:tt)+) => {
            for (occ, value) in &scoped.$($map)+ {
                assert_eq!(whole.$($map)+.get(occ), Some(value), "{context}: {occ}");
            }
            for occ in whole.$($map)+.keys() {
                if roots.iter().any(|root| is_under(occ, root)) {
                    assert!(scoped.$($map)+.contains_key(occ), "{context}: {occ} is missing");
                }
            }
        };
    }
    same_part!(instances);
    same_part!(layout);
    same_part!(world_transforms);
    same_part!(bindings.node_values);
    same_part!(bindings.resolved_styles);
    assert_eq!(scoped.tokens, whole.tokens, "{context}");
    assert_eq!(
        bindings_are_empty(&scoped.bindings),
        bindings_are_empty(&whole.bindings),
        "{context}"
    );
}

fn root_of(doc: &AkDesignDocument, target: &str) -> String {
    let roots = roots_of_target(doc, target).expect("target sits under a page root");
    assert_eq!(roots.len(), 1, "{target}");
    roots[0].1.as_str().to_owned()
}

fn crop(doc: &AkDesignDocument, view: &ResolvedView, target: &str) -> (f32, f32, f32, f32) {
    let id = resolve_target_node_id(doc, view, target).expect("target");
    let target = resolve_standalone_target(doc, view, &id).expect("standalone target");
    target.crop_bounds
}

fn assert_every_target_matches(doc: &AkDesignDocument) {
    let whole = view(doc, None);
    let nodes = doc.nodes.keys().map(|id| id.as_str().to_owned());
    let occurrences = whole.instances.keys().map(|occ| occ.as_str().to_owned());
    let targets: BTreeSet<String> = nodes.chain(occurrences).collect();
    assert!(targets.iter().any(|target| target.contains('/')));
    for target in &targets {
        let scoped = view(doc, Some(&[target]));
        let root = root_of(doc, target);
        assert_part_of(&whole, &scoped, &[&root], target);
        let others = scoped.instances.keys().filter(|occ| !is_under(occ, &root));
        assert_eq!(others.count(), 0, "{target} resolves only its own root");
        assert_eq!(crop(doc, &scoped, target), crop(doc, &whole, target));
    }
}

#[test]
fn every_target_resolves_like_in_the_whole_document() {
    let doc = document();
    let whole = view(&doc, None);
    let ink = |occ: &str| whole.bindings.node_values[&OccurrenceId::new(occ)].clone();
    assert_ne!(
        ink("one/one.row/one.r"),
        ink("chip/chip.dot"),
        "the pinned mode matters"
    );
    assert_every_target_matches(&doc);

    let (imported, _) = import_fig(&fig_bytes(&doc)).expect("import");
    assert_every_target_matches(&imported);

    let mut edited = imported;
    let label = NodeId::new("chip.label");
    let text = edited.nodes.get_mut(&label).and_then(|n| n.text.as_mut());
    text.expect("label").content = "A much longer label".to_owned();
    assert_every_target_matches(&edited);
}

#[test]
fn a_target_does_not_depend_on_the_rest_of_the_union() {
    let doc = document();
    let whole = view(&doc, None);
    // Nested in each other, sharing a master across pages, unrelated, and a whole page.
    for (union, roots) in [
        (["one", "one.card"], vec!["one"]),
        (["one.card", "two.card"], vec!["one", "two"]),
        (["plain.r", "chip.dot"], vec!["plain", "chip"]),
        (["screens", "one.r"], vec!["one", "two", "plain"]),
    ] {
        let both = view(&doc, Some(&union));
        assert_part_of(&whole, &both, &roots, &union.join("+"));
        for target in union.into_iter().filter(|target| *target != "screens") {
            let alone = view(&doc, Some(&[target]));
            assert_part_of(&both, &alone, &[&root_of(&doc, target)], target);
            assert_eq!(crop(&doc, &both, target), crop(&doc, &alone, target));
        }
    }
}

#[test]
fn a_scope_without_bindings_still_knows_that_the_document_binds() {
    let doc = document();
    let scoped = view(&doc, Some(&["plain"]));
    let own = |occ: &&OccurrenceId| is_under(occ, "plain");
    assert_eq!(scoped.bindings.node_values.keys().filter(own).count(), 0);
    assert!(!bindings_are_empty(&scoped.bindings));
}

#[test]
fn unknown_and_unplaced_targets_resolve_the_whole_document() {
    let mut doc = document();
    assert_eq!(view(&doc, Some(&["nowhere"])), view(&doc, None));
    let loose = NodeId::new("loose");
    let record = crate::ir::NodeRecord {
        id: loose.clone(),
        kind: crate::ir::NodeKind::Component,
        ..Default::default()
    };
    doc.nodes.insert(loose, record);
    assert_eq!(view(&doc, Some(&["loose"])), view(&doc, None));
}

#[test]
fn errors_and_limits_of_other_screens_do_not_fail_a_target() {
    let mut doc = document();
    let broken = doc.nodes.get_mut(&NodeId::new("one.r")).expect("node");
    broken
        .style_refs
        .insert("fill".to_owned(), "missing".to_owned());
    let resolve = |targets: Option<&[&str]>, limits: &DesignLimits| {
        resolve_scoped_view(&doc, None, None, &CosmicTextShaper::new(), limits, targets)
    };
    let limits = DesignLimits::default();
    assert!(resolve(None, &limits).is_err());
    assert!(resolve(Some(&["one"]), &limits).is_err());
    assert!(resolve(Some(&["two"]), &limits).is_ok());

    let tight = DesignLimits {
        max_expanded_instances: 4,
        ..limits
    };
    let error = resolve(Some(&["two"]), &tight).expect_err("the target itself is over the limit");
    assert!(matches!(error, DesignError::LimitExceeded { .. }));
    assert!(resolve(Some(&["plain"]), &tight).is_ok());
}

#[test]
fn render_only_import_draws_the_same_and_never_leaves_the_process() {
    let bytes = fig_bytes(&document());
    let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
    let source = FigImportSource::Bytes(&bytes);
    let (render_only, assets) =
        import_fig_for_render(source, RenderScope::Document, &budget, &limits).expect("import");
    let (editable, _) = import_fig(&bytes).expect("import");
    assert_eq!(render_only.nodes, editable.nodes);
    assert_eq!(render_only.pages, editable.pages);
    assert_eq!(view(&render_only, None), view(&editable, None));
    let clean = |doc: &AkDesignDocument| compute_invalidation_closure(doc, None, None);
    assert_eq!(clean(&render_only), clean(&editable));

    let mut copy = render_only.clone();
    copy.name = "edited".to_owned();
    let preserved = copy.preserved.clone().expect("preserved");
    assert!(preserved.clone().into_inner().wire_store.is_render_only());
    let formatter = AkDesignFormatter;
    let refusals = [
        ("compile", compile_fig(&copy, &assets, None).map(drop)),
        (
            "sidecar",
            serialize_fig_envelope_sidecar(&preserved, &copy, &budget).map(drop),
        ),
        (
            "split import",
            split_import(&copy, &assets, &formatter).map(drop),
        ),
        (
            "merge ours",
            merge_scenes(&editable, &copy, &editable).map(drop),
        ),
        (
            "merge theirs",
            merge_scenes(&editable, &editable, &copy).map(drop),
        ),
        (
            "merge base",
            merge_scenes(&copy, &editable, &editable).map(drop),
        ),
    ];
    for (path, result) in refusals {
        let error = result.expect_err(path).to_string();
        assert!(error.contains("rendering only"), "{path}: {error}");
    }
    assert!(serde_json::to_string(&copy).is_err());
}

#[test]
fn legacy_digests_on_demand_equal_the_eager_candidates() {
    let mut doc = document();
    let bound = doc.nodes.get_mut(&NodeId::new("one.r")).expect("node");
    let field = "opacity".to_owned();
    bound
        .variable_bindings
        .fields
        .insert(field, "$T.pad".to_owned());
    let eager = compute_legacy_baseline_digest_candidates(&doc);
    let current = compute_baseline_digests(&doc);
    assert!(
        eager
            .nodes
            .iter()
            .any(|(id, legacy)| legacy.iter().any(|d| *d != current.nodes[id]))
    );
    let mut matcher = LegacyDigestMatcher::new(&doc);
    for (id, candidates) in &eager.nodes {
        assert!(
            candidates
                .iter()
                .all(|digest| matcher.node_matches(id, digest))
        );
        assert!(!matcher.node_matches(id, "other"));
    }
    for (key, candidates) in &eager.styles {
        assert!(
            candidates
                .iter()
                .all(|digest| matcher.style_matches(key, digest))
        );
        assert!(!matcher.style_matches(key, "other"));
    }
}
