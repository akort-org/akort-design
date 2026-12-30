//! What a `.fig` older than an `extract` means to `sync-back`: it is the newer truth. Its layers come back
//! in place, and the component file that it does not know is deleted, like any component missing from a `.fig`.
//! The design has no `page` block: its page has the id that the parser also gives to every file without one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use akort_design::assets::validate::ValidationMode;
use akort_design::engine::{CommitReport, DesignEngine, RenderRequest};
use tempfile::TempDir;

const CARD: &str = r##"design "Card" version=1 {
  component "Button" id="btn" w=80 h=24 fill=#2563eb { text "Go" id="btn.t" fill=#ffffff }
  artboard "Card" id="card" x=200 w=200 h=100 fill=#ffffff {
    frame "Head" id="card.head" w=100 h=40 fill=#eeeeee {
      text "Title" id="card.title" fill=#111827
      instance "btn" id="card.go" y=20
    }
  }
}
"##;
const PAGE: &str = "pages/page-1.akd";
/// A node to extract, its file, and its component name.
const EXTRACTS: [(&str, &str, &str); 2] = [
    ("card.title", "components/title.akd", "Title"),
    ("card.head", "components/head.akd", "Head"),
];

/// Builds `source` in a directory of its own, so that the project never sees it.
fn fig(source: &str) -> Vec<u8> {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("card.akd"), source).expect("write");
    build(
        &DesignEngine::new(dir.path()).expect("engine"),
        dir.path(),
        "card.akd",
    )
}

fn build(engine: &DesignEngine, root: &Path, file: &str) -> Vec<u8> {
    let artifact = engine.compile_to_fig(file, None, None).expect("build");
    std::fs::read(root.join(artifact.path)).expect("read")
}

struct Project {
    dir: TempDir,
    engine: DesignEngine,
}

impl Project {
    fn import(source: &str) -> Self {
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join("old.fig"), fig(source)).expect("write");
        let engine = DesignEngine::new(dir.path()).expect("engine");
        engine.split_import("old.fig").expect("split import");
        Self { dir, engine }
    }

    fn extract(&self, (node, file, name): (&str, &str, &str)) {
        self.engine.extract(node, file, name).expect("extract");
        assert!(self.sources().contains_key(file));
    }

    /// Every `.akd` file and the manifest.
    fn sources(&self) -> BTreeMap<String, String> {
        let read = |rel: String| {
            let text = std::fs::read_to_string(self.dir.path().join(&rel)).expect("read");
            (rel, text)
        };
        let mut files = vec!["akdesign.toml".to_owned()];
        for folder in ["tokens", "components", "screens", "pages"] {
            let Ok(entries) = std::fs::read_dir(self.dir.path().join(folder)) else {
                continue;
            };
            files.extend(entries.map(|entry| {
                let name = entry.expect("entry").file_name();
                format!("{folder}/{}", name.to_str().expect("utf-8"))
            }));
        }
        files.into_iter().map(read).collect()
    }

    fn png(&self, file: &str, node: &str) -> Vec<u8> {
        let request = RenderRequest::default();
        let result = self.engine.render(file, Some(node), &request);
        result.expect("render on the CPU").output.png_bytes
    }

    /// Syncs `name` and proves that the result is a valid project that draws the same as the `.fig`.
    fn sync(&self, name: &str) -> CommitReport {
        let report = self.engine.sync_back(name).expect("sync back");
        let sources = self.sources();
        let mut ids = BTreeSet::new();
        for (rel, text) in &sources {
            for line in text.lines() {
                if let Some(used) = line.strip_prefix("use \"") {
                    let target = used.split('"').next().expect("path");
                    assert!(sources.contains_key(target), "{rel} uses {target}");
                } else if let Some((_, rest)) = line.split_once(" id=\"") {
                    let id = rest.split('"').next().expect("id");
                    assert!(ids.insert(id.to_owned()), "`{id}` is declared twice");
                }
            }
            let is_part = rel.starts_with("components/") || rel.starts_with("screens/");
            let used = format!("use \"{rel}\"");
            assert!(
                !is_part || sources.values().any(|text| text.contains(&used)),
                "nothing uses {rel}"
            );
        }
        for page in sources.keys().filter(|rel| rel.starts_with("pages/")) {
            let check = self.engine.check(page, ValidationMode::StrictAuthoring);
            assert!(check.expect("check").passed, "{page}");
            for node in ["card", "btn"] {
                assert_eq!(self.png(page, node), self.png(name, node), "{node}");
            }
        }
        report
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.dir.path().join(name), bytes).expect("write");
    }
}

#[test]
fn a_fig_without_edits_changes_nothing() {
    let project = Project::import(CARD);
    let before = project.sources();
    let report = project.sync("old.fig");
    assert_eq!((report.applied_writes, report.applied_deletes), (0, 0));
    assert_eq!(project.sources(), before);
}

#[test]
fn an_older_fig_takes_the_extract_back() {
    for extract in EXTRACTS {
        let project = Project::import(CARD);
        let before = project.sources();
        project.extract(extract);
        let report = project.sync("old.fig");
        assert_eq!(report.applied_deletes, 1, "{extract:?}");
        assert_eq!(project.sources(), before, "{extract:?}");
    }
}

#[test]
fn an_older_fig_with_an_edit_brings_the_edit() {
    let edits = [
        ("\"Title\" id", "\"Changed\" id"),
        ("fill=#eeeeee", "fill=#ffee00"),
        ("\"Go\"", "\"Run\""),
    ];
    let edited = edits.iter().fold(CARD.to_owned(), |text, (from, to)| {
        assert!(text.contains(from), "{from}");
        text.replace(from, to)
    });
    let edited = fig(&edited);
    for extract in EXTRACTS {
        let project = Project::import(CARD);
        let old_png = project.png("old.fig", "card");
        project.extract(extract);
        project.write("edited.fig", &edited);
        project.sync("edited.fig");
        assert_ne!(project.png(PAGE, "card"), old_png, "{extract:?}");
        let sources = project.sources();
        assert!(!sources.contains_key(extract.1), "{extract:?}");
        let screen = &sources["screens/card.akd"];
        assert!(screen.contains("text \"Changed\" id=\"card.title\""));
        assert!(screen.contains("fill=#ffee00"), "{screen}");
        assert!(sources["components/button.akd"].contains("text \"Run\" id=\"btn.t\""));
    }
}

#[test]
fn a_fig_built_after_the_extract_keeps_the_component() {
    for extract in EXTRACTS {
        let project = Project::import(CARD);
        project.extract(extract);
        let mut before = project.sources();
        project.write("new.fig", &build(&project.engine, project.dir.path(), PAGE));
        let report = project.sync("new.fig");
        assert_eq!(report.applied_deletes, 0, "{extract:?}");
        let mut after = project.sources();
        // The screen now names the component by its id and drops a `use` that it no longer needs.
        let screen = after.remove("screens/card.akd").expect("screen");
        before.remove("screens/card.akd").expect("screen");
        assert_eq!(after, before, "{extract:?}");
        assert!(screen.contains(&format!("use \"{}\"", extract.1)));
        let again = project.sync("new.fig");
        assert_eq!((again.applied_writes, again.applied_deletes), (0, 0));
    }
}

#[test]
fn a_page_is_found_by_its_name_in_its_own_file() {
    let paged = |id: &str| {
        let open = format!("version=1 {{\n  page \"Page 1\" id=\"{id}\" {{");
        format!("{}}}\n", CARD.replacen("version=1 {", &open, 1))
    };
    let project = Project::import(&paged("pg.one"));
    let before = project.sources();
    project.write("other.fig", &fig(&paged("pg.two")));
    project.sync("other.fig");
    let mut expected = before;
    let page = expected.get_mut(PAGE).expect("page");
    *page = page.replace("pg.one", "pg.two");
    assert_eq!(project.sources(), expected);
}
