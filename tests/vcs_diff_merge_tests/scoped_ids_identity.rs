//! Page and node identity across file additions, wraps and file renames in 3-way merges.

use akort_design::fs::{JailedFs, WorkspaceFs};
use akort_design::ir::{AkDesignDocument, DiffValue, NodeId, PageMeta, ParseMode, scoped_id};
use akort_design::lang::AkDesignParser;
use akort_design::linker::{MANIFEST_FILE, link_project, load_project_graph};
use akort_design::vcs::{MergeResult, diff_documents, merge_scenes, validate_document_invariants};
use tempfile::TempDir;

use crate::scoped_ids_fig::roundtrip_project_fig;

type Files<'a> = [(&'a str, &'a str)];

fn linked(files: &Files<'_>) -> AkDesignDocument {
    let dir = TempDir::new().expect("temp dir");
    let fs = JailedFs::new(dir.path()).expect("jailed fs");
    let pages: Vec<String> = files.iter().map(|(rel, _)| format!("{rel:?}")).collect();
    let manifest = format!("name = \"identity\"\npages = [{}]\n", pages.join(", "));
    fs.write_atomic(MANIFEST_FILE, manifest.as_bytes())
        .expect("write manifest");
    for (rel, body) in files {
        fs.write_atomic(rel, body.as_bytes()).expect("write file");
    }
    let graph = load_project_graph(&fs, &AkDesignParser, MANIFEST_FILE, ParseMode::Strict)
        .expect("load graph");
    link_project(graph).expect("link project").document
}

fn fig(files: &Files<'_>) -> AkDesignDocument {
    let pages: Vec<&str> = files.iter().map(|(rel, _)| *rel).collect();
    roundtrip_project_fig(files, &pages)
}

type Loader = fn(&Files<'_>) -> AkDesignDocument;

const LOADERS: [(&str, Loader); 2] = [("linked", linked), ("fig", fig)];

fn merge(
    label: &str,
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
) -> MergeResult {
    let merged = merge_scenes(base, ours, theirs).unwrap_or_else(|e| panic!("{label}: {e}"));
    validate_document_invariants(&merged.document).unwrap_or_else(|e| panic!("{label}: {e}"));
    merged
}

fn assert_clean(label: &str, merged: &MergeResult) {
    assert!(
        merged.conflicts.is_empty(),
        "{label}: {:#?}",
        merged.conflicts
    );
}

fn page_named<'a>(label: &str, doc: &'a AkDesignDocument, name: &str) -> &'a PageMeta {
    let found: Vec<&PageMeta> = doc.pages.iter().filter(|p| p.name == name).collect();
    assert_eq!(found.len(), 1, "{label}: page {name:?} in {:#?}", doc.pages);
    found[0]
}

fn tree(doc: &AkDesignDocument) -> Vec<(NodeId, String, Vec<NodeId>)> {
    let pages = doc
        .pages
        .iter()
        .map(|p| (p.id.clone(), p.name.clone(), p.root_children.clone()));
    let nodes = doc
        .nodes
        .values()
        .map(|n| (n.id.clone(), n.name.clone(), n.children.clone()));
    pages.chain(nodes).collect()
}

fn page(name: &str, id: &str, frame: &str, inner: &str) -> String {
    format!(
        "page \"{name}\" id=\"{id}\" {{\n  artboard \"{frame}\" id=\"{frame}\" w=400 h=300 {{\n{inner}\n  }}\n}}\n"
    )
}

fn rect(id: &str, width: u32) -> String {
    format!("rect \"{id}\" id=\"{id}\" w={width} h=20 fill=#ff0000")
}

#[test]
fn identical_merge_keeps_a_page_and_a_node_that_share_a_local_id() {
    let home = page("Home", "shared", "home", &rect("hero", 40));
    let settings = page("Settings", "prefs", "settings", &rect("shared", 50));
    for (label, load) in LOADERS {
        let doc = load(&[
            ("screens/home.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        assert!(diff_documents(&doc, &doc).changes.is_empty(), "{label}");
        let merged = merge(label, &doc, &doc, &doc);
        assert_clean(label, &merged);
        assert_eq!(tree(&merged.document), tree(&doc), "{label}");

        let again = merge(label, &merged.document, &merged.document, &merged.document);
        assert_clean(label, &again);
        assert_eq!(tree(&again.document), tree(&doc), "{label}");
    }
}

#[test]
fn adding_a_node_with_the_local_id_of_a_page_keeps_edits_of_the_page() {
    let home = |name: &str| page(name, "shared", "home", &rect("hero", 40));
    let settings = page("Settings", "prefs", "settings", &rect("shared", 50));
    for (label, load) in LOADERS {
        let base = load(&[("screens/home.akd", &home("Home"))]);
        let renamed = load(&[("screens/home.akd", &home("Home v2"))]);
        let added = load(&[
            ("screens/home.akd", &home("Home")),
            ("screens/settings.akd", &settings),
        ]);
        for (ours, theirs) in [(&renamed, &added), (&added, &renamed)] {
            let merged = merge(label, &base, ours, theirs);
            assert_clean(label, &merged);
            assert_eq!(merged.document.pages.len(), 2, "{label}");
            let kept = page_named(label, &merged.document, "Home v2");
            assert_eq!(kept.root_children, [NodeId::new("home")], "{label}");
        }
    }
}

#[test]
fn one_side_adds_a_page_and_the_other_a_node_with_the_same_local_id() {
    let home = page("Home", "main", "home", &rect("hero", 40));
    let extra_page = page("Extra", "shared", "extra", &rect("extra-box", 40));
    let extra_node = page("Other", "other-page", "other", &rect("shared", 50));
    for (label, load) in LOADERS {
        let base = load(&[("screens/home.akd", &home)]);
        let ours = load(&[
            ("screens/home.akd", &home),
            ("screens/extra.akd", &extra_page),
        ]);
        let theirs = load(&[
            ("screens/home.akd", &home),
            ("screens/other.akd", &extra_node),
        ]);
        let merged = merge(label, &base, &ours, &theirs);
        assert_clean(label, &merged);
        let extra = page_named(label, &merged.document, "Extra");
        assert_eq!(extra.root_children, [NodeId::new("extra")], "{label}");
        let other = &merged.document.nodes[&NodeId::new("other")];
        assert_eq!(other.children.len(), 1, "{label}");
        assert_ne!(other.children[0], extra.id, "{label}");
    }
}

#[test]
fn adding_a_file_with_the_same_page_id_keeps_the_rename_of_the_first_page() {
    let home = |name: &str| page(name, "main", "home", &rect("hero", 40));
    // The new file starts as a copy, so only the page name and one more layer tell the two apart.
    let copy = page(
        "Settings",
        "main",
        "home",
        &format!("{}\n{}", rect("hero", 40), rect("extra", 10)),
    );
    let settings = page("Settings", "main", "settings", &rect("toggle", 50));
    for (label, load) in LOADERS {
        for second in [&settings, &copy] {
            let base = load(&[("screens/home.akd", &home("Home"))]);
            let renamed = load(&[("screens/home.akd", &home("Home v2"))]);
            let added = load(&[
                ("screens/home.akd", &home("Home")),
                ("screens/settings.akd", second),
            ]);
            for (ours, theirs) in [(&renamed, &added), (&added, &renamed)] {
                let is_copy = std::ptr::eq(second, &copy);
                if is_copy && label == "fig" {
                    // Without filenames in base.fig, an intact copy and a renamed/edited original
                    // are indistinguishable, so merge refuses to guess silently.
                    if let Ok(merged) = merge_scenes(&base, ours, theirs) {
                        validate_document_invariants(&merged.document)
                            .unwrap_or_else(|e| panic!("{label}: {e}"));
                        assert!(!merged.conflicts.is_empty(), "{label}: must conflict");
                    }
                    continue;
                }
                let merged = merge(label, &base, ours, theirs);
                assert_clean(label, &merged);
                let names: Vec<&str> = merged
                    .document
                    .pages
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect();
                assert_eq!(names, ["Home v2", "Settings"], "{label}");
                assert!(
                    merged
                        .conflicts
                        .iter()
                        .all(|c| !c.node_id.starts_with("page:")),
                    "{label}: {:#?}",
                    merged.conflicts
                );
            }
        }
    }
}

#[test]
fn deleting_one_of_two_same_id_pages_on_each_side_keeps_them_apart() {
    let home = page("Home", "main", "home", &rect("hero", 40));
    let settings = page("Settings", "main", "settings", &rect("toggle", 50));
    for (label, load) in LOADERS {
        let base = load(&[
            ("screens/home.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        let ours = load(&[("screens/home.akd", &home)]);
        let theirs = load(&[("screens/settings.akd", &settings)]);
        let merged = merge(label, &base, &ours, &theirs);
        assert_clean(label, &merged);
        assert!(merged.document.pages.is_empty(), "{label}");
        assert!(merged.document.nodes.is_empty(), "{label}");
    }
}

fn card(id: &str, save_width: u32) -> String {
    format!(
        "frame \"card\" id=\"{id}\" w=200 h=100 {{\n{}\n}}",
        rect("save", save_width)
    )
}

fn wrap(id: &str, inner: &str) -> String {
    format!("frame \"{id}\" id=\"{id}\" w=220 h=120 {{\n{inner}\n}}")
}

#[test]
fn wrapping_a_container_keeps_the_identity_of_its_children() {
    let home = |inner: &str| page("Home", "home-page", "home", inner);
    // In the second round the container itself has a second holder too.
    let plain_save = page("Settings", "prefs", "settings", &rect("save", 50));
    let whole_card = page("Settings", "prefs", "settings", &card("card", 50));
    for (label, load) in LOADERS {
        for (second, wrapped) in [
            (&plain_save, wrap("wrapper", &card("card", 80))),
            (&whole_card, wrap("wrapper", &card("card", 80))),
            (
                &whole_card,
                wrap("outer", &wrap("wrapper", &card("card", 80))),
            ),
        ] {
            let base = load(&[("screens/home.akd", &home(&card("card", 80)))]);
            let ours = load(&[
                ("screens/home.akd", &home(&wrapped)),
                ("screens/settings.akd", second),
            ]);
            let theirs = load(&[("screens/home.akd", &home(&card("card", 120)))]);
            for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
                let merged = merge(label, &base, o, t);
                assert_clean(label, &merged);
                let doc = &merged.document;
                let save = &doc.nodes[&scoped_id("save", "screens/home.akd")];
                assert!((save.width - 120.0).abs() < f32::EPSILON, "{label}");
                let other = &doc.nodes[&scoped_id("save", "screens/settings.akd")];
                assert!((other.width - 50.0).abs() < f32::EPSILON, "{label}");
                let holder = &doc.nodes[save.parent.as_ref().expect("card")];
                assert_eq!(holder.parent, Some(NodeId::new("wrapper")), "{label}");
            }
        }
    }
}

#[test]
fn moving_a_node_keeps_its_identity_when_the_other_side_adds_a_second_holder() {
    let home = |left: &str, right: &str| {
        let inner = format!("{}\n{}", wrap("left", left), wrap("right", right));
        page("Home", "home-page", "home", &inner)
    };
    let settings = page("Settings", "prefs", "settings", &rect("save", 50));
    let gap = rect("gap", 5);
    for (label, load) in LOADERS {
        let start = home(&rect("save", 80), &gap);
        let base = load(&[("screens/home.akd", &start)]);
        let ours = load(&[(
            "screens/home.akd",
            &home("", &format!("{gap}\n{}", rect("save", 80))),
        )]);
        let theirs = load(&[
            ("screens/home.akd", &start),
            ("screens/settings.akd", &settings),
        ]);
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            let merged = merge(label, &base, o, t);
            assert_clean(label, &merged);
            let save = &merged.document.nodes[&scoped_id("save", "screens/home.akd")];
            assert_eq!(save.parent, Some(NodeId::new("right")), "{label}");
        }
    }
}

fn assert_rename_conflict(label: &str, merged: &MergeResult) {
    let text = |file: &str| DiffValue::String(file.to_owned());
    assert_eq!(
        merged.conflicts.len(),
        1,
        "{label}: {:#?}",
        merged.conflicts
    );
    let conflict = &merged.conflicts[0];
    assert_eq!(
        (conflict.node_id.as_str(), conflict.property.as_str()),
        ("file:screens/home.akd", "path"),
        "{label}"
    );
    assert_eq!(
        [&conflict.base, &conflict.ours, &conflict.theirs],
        [
            &text("screens/home.akd"),
            &text("screens/ours.akd"),
            &text("screens/theirs.akd")
        ],
        "{label}"
    );
}

#[test]
fn divergent_file_renames_report_one_conflict_and_keep_ours() {
    let home = page("Home", "main", "screen", &rect("header", 40));
    let settings = page("Settings", "main", "screen", &rect("header", 50));
    for (label, load) in LOADERS {
        let project = |file: &str| load(&[(file, &home), ("screens/settings.akd", &settings)]);
        let (base, ours, theirs) = (
            project("screens/home.akd"),
            project("screens/ours.akd"),
            project("screens/theirs.akd"),
        );
        let merged = merge(label, &base, &ours, &theirs);
        assert_rename_conflict(label, &merged);
        assert_eq!(tree(&merged.document), tree(&ours), "{label}");

        assert_clean(label, &merge(label, &base, &ours, &ours));
        assert_clean(label, &merge(label, &base, &ours, &base));
        assert_clean(label, &merge(label, &base, &base, &theirs));
    }
}

#[test]
fn divergent_rename_of_the_only_file_reports_a_conflict() {
    let home = page("Home", "main", "screen", &rect("header", 40));
    let [base, ours, theirs] = ["screens/home.akd", "screens/ours.akd", "screens/theirs.akd"]
        .map(|file| linked(&[(file, &home)]));
    let merged = merge("linked", &base, &ours, &theirs);
    assert_rename_conflict("linked", &merged);
    assert_eq!(merged.document.nodes.len(), 2);
}

#[test]
fn divergent_rename_next_to_an_added_file_still_reports_a_conflict() {
    let inner = format!("{}\n{}", rect("header", 40), rect("hero", 40));
    let home = page("Home", "main", "screen", &inner);
    let settings = page("Settings", "main", "screen", &rect("header", 50));
    let added = page("About", "main", "screen", &rect("header", 60));
    for (label, load) in LOADERS {
        let base = load(&[
            ("screens/home.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        let ours = load(&[
            ("screens/ours.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        let theirs = load(&[
            ("screens/theirs.akd", &home),
            ("screens/settings.akd", &settings),
            ("screens/about.akd", &added),
        ]);
        let merged = merge(label, &base, &ours, &theirs);
        assert_rename_conflict(label, &merged);
        assert_eq!(merged.document.pages.len(), 3, "{label}");
    }
}

#[test]
fn divergent_rename_next_to_an_identical_copy_names_every_possible_target() {
    let home = page("Home", "main", "screen", &rect("header", 40));
    let settings = page("Settings", "main", "screen", &rect("header", 50));
    for (label, load) in LOADERS {
        let base = load(&[
            ("screens/home.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        let ours = load(&[
            ("screens/ours.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        let theirs = load(&[
            ("screens/theirs.akd", &home),
            ("screens/copy.akd", &home),
            ("screens/settings.akd", &settings),
        ]);
        let paths = |merged: &MergeResult| {
            assert_eq!(
                merged.conflicts.len(),
                1,
                "{label}: {:#?}",
                merged.conflicts
            );
            let conflict = &merged.conflicts[0];
            assert_eq!(conflict.node_id, "file:screens/home.akd", "{label}");
            [conflict.ours.clone(), conflict.theirs.clone()]
        };
        let one = DiffValue::String("screens/ours.akd".to_owned());
        let several = DiffValue::String("screens/copy.akd or screens/theirs.akd".to_owned());
        assert_eq!(
            paths(&merge(label, &base, &ours, &theirs)),
            [one.clone(), several.clone()]
        );
        assert_eq!(paths(&merge(label, &base, &theirs, &ours)), [several, one]);
    }
}

#[test]
fn reusing_old_page_name_does_not_redirect_background_edit_to_new_page() {
    let page_with_bg = |name: &str, bg: &str, frame: &str, inner: &str| {
        format!(
            "page \"{name}\" id=\"main\" bg={bg} {{\n  artboard \"{frame}\" id=\"{frame}\" w=400 h=300 {{\n{inner}\n  }}\n}}\n"
        )
    };
    let orig = page_with_bg("Home", "#111111", "home", &rect("hero", 40));
    let revised = page_with_bg("Home revised", "#111111", "home", &rect("hero", 40));
    let fresh_home = page_with_bg("Home", "#222222", "fresh", &rect("banner", 80));
    let edited_bg = page_with_bg("Home", "#336699", "home", &rect("hero", 40));

    for (label, load) in LOADERS {
        let base = load(&[("screens/home.akd", &orig)]);
        let ours = load(&[
            ("screens/home.akd", &revised),
            ("screens/new-home.akd", &fresh_home),
        ]);
        let theirs = load(&[("screens/home.akd", &edited_bg)]);
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            let merged = merge(label, &base, o, t);
            assert_clean(label, &merged);
            let kept_revised = page_named(label, &merged.document, "Home revised");
            let kept_fresh = page_named(label, &merged.document, "Home");
            assert_eq!(
                kept_revised.background.map(|c| c.to_hex_string()),
                Some("#336699".to_owned()),
                "{label}: background edit must land on Home revised"
            );
            assert_eq!(
                kept_fresh.background.map(|c| c.to_hex_string()),
                Some("#222222".to_owned()),
                "{label}: brand-new Home page must keep its own background"
            );
        }
    }
}

#[test]
fn copy_plus_trimmed_rename_does_not_silently_apply_edits_to_copy() {
    let base_home = page(
        "Home",
        "main",
        "screen",
        &format!("{}\n{}", rect("card", 100), rect("extra", 50)),
    );
    let trimmed_home = page("Home", "main", "screen", &rect("card", 100));
    let edited_home = page(
        "Home edited",
        "main",
        "screen",
        &format!("{}\n{}", rect("card", 160), rect("extra", 50)),
    );
    let settings = page("Settings", "prefs", "settings", &rect("toggle", 50));

    for (label, load) in LOADERS {
        let base = load(&[
            ("screens/home.akd", &base_home),
            ("screens/settings.akd", &settings),
        ]);
        let ours = load(&[
            ("screens/copy.akd", &base_home),
            ("screens/renamed.akd", &trimmed_home),
            ("screens/settings.akd", &settings),
        ]);
        let theirs = load(&[
            ("screens/home.akd", &edited_home),
            ("screens/settings.akd", &settings),
        ]);
        // Without a concurrent edit on the removed file, copy + trimmed rename merges cleanly.
        let one_sided = merge(label, &base, &ours, &base);
        assert_clean(label, &one_sided);

        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            match merge_scenes(&base, o, t) {
                Ok(merged) => {
                    validate_document_invariants(&merged.document)
                        .unwrap_or_else(|e| panic!("{label}: {e}"));
                    assert!(
                        !merged.conflicts.is_empty(),
                        "{label}: ambiguous copy + trimmed rename vs edit must conflict instead of silently editing copy"
                    );
                    let copy_card = &merged.document.nodes[&scoped_id("card", "screens/copy.akd")];
                    assert!(
                        (copy_card.width - 100.0).abs() < f32::EPSILON,
                        "{label}: copy.akd#card must NOT silently absorb edits (got width={})",
                        copy_card.width
                    );
                }
                Err(err) => {
                    assert_eq!(
                        label, "fig",
                        "linked merge knows every file and must produce conflicts, not error: {err}"
                    );
                }
            }
        }
    }
}

#[test]
fn intact_copy_does_not_absorb_background_edit_from_renamed_trimmed_original() {
    let page_with_bg = |name: &str, bg: &str, inner: &str| {
        format!(
            "page \"{name}\" id=\"main\" bg={bg} {{\n  artboard \"screen\" id=\"screen\" w=400 h=300 {{\n{inner}\n  }}\n}}\n"
        )
    };
    let two_layers = format!("{}\n{}", rect("hero", 40), rect("extra", 20));
    let orig = page_with_bg("Home", "#111111", &two_layers);
    let trimmed_renamed = page_with_bg("Home revised", "#111111", &rect("hero", 40));
    let edited_bg = page_with_bg("Home", "#336699", &two_layers);

    for (label, load) in LOADERS {
        let base = load(&[("screens/home.akd", &orig)]);
        let ours = load(&[
            ("screens/home.akd", &trimmed_renamed),
            ("screens/copy.akd", &orig),
        ]);
        let theirs = load(&[("screens/home.akd", &edited_bg)]);
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            match merge_scenes(&base, o, t) {
                Ok(merged) => {
                    validate_document_invariants(&merged.document)
                        .unwrap_or_else(|e| panic!("{label}: {e}"));
                    if label == "linked" {
                        assert_clean(label, &merged);
                        let revised = page_named(label, &merged.document, "Home revised");
                        let copy = page_named(label, &merged.document, "Home");
                        assert_eq!(
                            revised.background.map(|c| c.to_hex_string()),
                            Some("#336699".to_owned()),
                            "{label}: linked mode must apply background edit to Home revised"
                        );
                        assert_eq!(
                            copy.background.map(|c| c.to_hex_string()),
                            Some("#111111".to_owned()),
                            "{label}: copy must keep its original background"
                        );
                    } else {
                        assert!(
                            !merged.conflicts.is_empty(),
                            "{label}: file-less .fig merge must conflict rather than silently redirect edit to copy"
                        );
                        for p in merged.document.pages.iter().filter(|p| p.name == "Home") {
                            assert_ne!(
                                p.background.map(|c| c.to_hex_string()),
                                Some("#336699".to_owned()),
                                "{label}: intact copy page must NOT absorb background edit"
                            );
                        }
                    }
                }
                Err(err) => {
                    assert_eq!(label, "fig", "linked mode knows files: {err}");
                }
            }
        }
    }
}

#[test]
fn renamed_file_with_most_layers_replaced_and_intact_copy_does_not_redirect_edits_to_copy() {
    let page_with_bg = |name: &str, bg: &str, inner: &str| {
        format!(
            "page \"{name}\" id=\"main\" bg={bg} {{\n  artboard \"screen\" id=\"screen\" w=400 h=300 {{\n{inner}\n  }}\n}}\n"
        )
    };
    let six_layers = format!(
        "{}\n{}\n{}\n{}\n{}",
        rect("card", 100),
        rect("old-a", 10),
        rect("old-b", 10),
        rect("old-c", 10),
        rect("old-d", 10),
    );
    let replaced_layers = format!(
        "{}\n{}\n{}\n{}\n{}",
        rect("card", 100),
        rect("new-a", 10),
        rect("new-b", 10),
        rect("new-c", 10),
        rect("new-d", 10),
    );
    let edited_layers = format!(
        "{}\n{}\n{}\n{}\n{}",
        rect("card", 180),
        rect("old-a", 10),
        rect("old-b", 10),
        rect("old-c", 10),
        rect("old-d", 10),
    );
    let base_home = page_with_bg("Home", "#111111", &six_layers);
    let renamed_home = page_with_bg("Home", "#111111", &replaced_layers);
    let edited_home = page_with_bg("Home", "#336699", &edited_layers);
    let settings = page("Settings", "prefs", "settings", &rect("toggle", 50));

    for (label, load) in LOADERS {
        let base = load(&[
            ("screens/home.akd", &base_home),
            ("screens/settings.akd", &settings),
        ]);
        let ours = load(&[
            ("screens/copy.akd", &base_home),
            ("screens/renamed.akd", &renamed_home),
            ("screens/settings.akd", &settings),
        ]);
        let theirs = load(&[
            ("screens/home.akd", &edited_home),
            ("screens/settings.akd", &settings),
        ]);
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            match merge_scenes(&base, o, t) {
                Ok(merged) => {
                    validate_document_invariants(&merged.document)
                        .unwrap_or_else(|e| panic!("{label}: {e}"));
                    assert!(
                        !merged.conflicts.is_empty(),
                        "{label}: renamed+replaced file alongside intact copy must conflict, not edit copy"
                    );
                    let copy_card = &merged.document.nodes[&scoped_id("card", "screens/copy.akd")];
                    assert!(
                        (copy_card.width - 100.0).abs() < f32::EPSILON,
                        "{label}: copy.akd#card must NOT absorb width edit"
                    );
                }
                Err(err) => {
                    assert_eq!(label, "fig", "linked mode must conflict cleanly: {err}");
                }
            }
        }
    }
}
