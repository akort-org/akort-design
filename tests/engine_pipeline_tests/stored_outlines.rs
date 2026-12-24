//! Imported vectors whose text is built again without the envelope that holds their stored outlines.

use std::path::Path;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::RgbaImage;
use akort_design::kiwi::{
    KiwiValue, decode_binary_schema, decode_commands_blob, decode_fig_container, decode_message,
    read_zip_archive,
};
use tempfile::TempDir;

use crate::common::write_workspace_file;

const SOURCE: &str = r##"design "Shapes" version=1 {
  artboard "Screen" id="screen" w=200 h=120 fill=#ffffff {
    vector "Ring" id="ring" x=10 y=10 w=60 h=60 path="M0 0h60v60h-60zm15 15h30v30h-30z" winding="EVENODD" fill=#2563eb
    vector "Wedge" id="wedge" x=80 y=10 w=40 h=60 path="M0 0L40 30L0 60Z" fill=#16a34a { stroke #dc2626 weight=3 }
    vector "Line" id="line" x=130 y=20 w=50 h=40 path="M0 0L50 40" { stroke #111827 weight=2 }
  }
}
"##;
const TEXT: &str = "back.akdesign";
const ENVELOPE: &str = "back.akdesign.fig-envelope.json";

struct Imported {
    dir: TempDir,
    engine: DesignEngine,
}

impl Imported {
    /// [`SOURCE`] as a `.fig` and that file imported again.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        write_workspace_file(dir.path(), "doc.akdesign", SOURCE.as_bytes());
        let engine = DesignEngine::new(dir.path()).unwrap();
        let imported = Self { dir, engine };
        imported.compile("doc.akdesign", "first.fig").unwrap();
        imported.engine.import("first.fig", "back").unwrap();
        imported
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.root().join(TEXT)).unwrap()
    }

    fn compile(&self, entry: &str, out: &str) -> Result<Vec<u8>, String> {
        let built = self.engine.compile_to_fig(entry, None, None);
        let built = built.map_err(|error| error.to_string())?;
        let bytes = std::fs::read(self.root().join(&built.path)).unwrap();
        write_workspace_file(self.root(), out, &bytes);
        Ok(bytes)
    }

    fn render(&self, file: &str) -> RgbaImage {
        let id = akort_design::kiwi::import_fig(&std::fs::read(self.root().join(file)).unwrap());
        let (doc, _) = id.unwrap();
        let screen = doc
            .nodes
            .values()
            .find(|node| node.name == "Screen")
            .unwrap();
        let request = RenderRequest::default();
        let rendered = self
            .engine
            .render_direct(file, Some(screen.id.as_str()), &request);
        rendered.unwrap().output.image
    }
}

/// The decoded outline behind every number in the geometry of every node; `None` for a number that leads nowhere.
fn outlines(fig: &[u8]) -> Vec<(String, Option<String>)> {
    let zip = read_zip_archive(fig).unwrap();
    let container = decode_fig_container(&zip["canvas.fig"]).unwrap();
    let schema = decode_binary_schema(&container.schema_raw).unwrap();
    let message = decode_message(&schema, "Message", &container.data_raw).unwrap();
    let blobs = message
        .field("blobs")
        .and_then(KiwiValue::as_array)
        .unwrap();
    let mut found = Vec::new();
    for node in message
        .field("nodeChanges")
        .and_then(KiwiValue::as_array)
        .unwrap()
    {
        let name = node
            .field("name")
            .and_then(KiwiValue::as_str)
            .unwrap_or_default();
        for geometry in ["fillGeometry", "strokeGeometry"] {
            for path in node
                .field(geometry)
                .and_then(KiwiValue::as_array)
                .unwrap_or_default()
            {
                let number = path
                    .field("commandsBlob")
                    .and_then(KiwiValue::as_u32)
                    .unwrap();
                let blob = blobs
                    .get(number as usize)
                    .and_then(|blob| blob.field("bytes"));
                let bytes = blob.and_then(KiwiValue::as_bytes);
                let outline = bytes.map(|bytes| decode_commands_blob(bytes).unwrap_or_default());
                found.push((format!("{name} {geometry}"), outline));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn text_alone_builds_the_outlines_it_says() {
    let imported = Imported::new();
    let text = imported.text();
    assert!(text.contains("fill-geometry-blobs=["), "{text}");
    let whole = imported.compile(TEXT, "whole.fig").unwrap();

    std::fs::remove_file(imported.root().join(ENVELOPE)).unwrap();
    let rebuilt = imported.compile(TEXT, "rebuilt.fig").unwrap();
    let found = outlines(&rebuilt);
    assert_eq!(found.len(), 4, "{found:?}");
    assert_eq!(found, outlines(&whole));
    assert_eq!(imported.render("rebuilt.fig"), imported.render("first.fig"));
}

#[test]
fn an_edited_path_wins_over_numbers_that_lead_nowhere() {
    let imported = Imported::new();
    std::fs::remove_file(imported.root().join(ENVELOPE)).unwrap();
    let edited = imported
        .text()
        .replace("M 0 0 L 40 30 L 0 60 Z", "M 0 0 L 20 30 L 0 60 Z");
    assert_ne!(edited, imported.text());
    write_workspace_file(imported.root(), TEXT, edited.as_bytes());
    let found = outlines(&imported.compile(TEXT, "edited.fig").unwrap());
    let fill = found.iter().find(|(name, _)| name == "Wedge fillGeometry");
    let outline = fill.and_then(|(_, outline)| outline.as_deref());
    assert_eq!(outline, Some("M 0 0 L 20 30 L 0 60 Z"));
}

#[test]
fn a_number_without_envelope_and_path_is_an_error() {
    let imported = Imported::new();
    let text = imported.text();
    let line = text.lines().find(|line| line.contains("\"Ring\"")).unwrap();
    let start = line.find(" path=\"").unwrap();
    let end = start + 7 + line[start + 7..].find('"').unwrap() + 1;
    let bare = text.replace(&line[start..end], "");
    write_workspace_file(imported.root(), TEXT, bare.as_bytes());
    imported
        .compile(TEXT, "kept.fig")
        .expect("the envelope still holds the outline");

    std::fs::remove_file(imported.root().join(ENVELOPE)).unwrap();
    let error = imported.compile(TEXT, "broken.fig").unwrap_err();
    for part in ["`Ring`", "back.akdesign", "envelope", "path"] {
        assert!(error.contains(part), "{error}");
    }
}

#[test]
fn a_stroke_outline_in_words_reaches_a_frame_without_envelope() {
    let outline = "M 0 0 L 40 0 L 40 2 L 0 2 Z";
    let source = format!(
        r##"design "Frame" version=1 {{
  artboard "Screen" id="screen" w=100 h=60 {{
    frame "Card" id="card" x=5 y=5 w=40 h=20 baked-stroke-path="{outline}" stroke-geometry-blobs=[7] fill=#ffffff {{ stroke #111827 weight=2 }}
  }}
}}
"##
    );
    let dir = TempDir::new().unwrap();
    write_workspace_file(dir.path(), "doc.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).unwrap();
    let built = engine.compile_to_fig("doc.akdesign", None, None).unwrap();
    let found = outlines(&std::fs::read(dir.path().join(&built.path)).unwrap());
    let expected = ("Card strokeGeometry".to_owned(), Some(outline.to_owned()));
    assert!(found.contains(&expected), "{found:?}");
}

#[test]
fn the_line_of_a_stroked_vector_is_in_the_text() {
    let imported = Imported::new();
    let text = imported.text();
    let line = r#" outline="M 0 0 L 50 40""#;
    assert!(text.contains(line), "{text}");
    let whole = imported.compile(TEXT, "whole.fig").unwrap();
    write_workspace_file(imported.root(), TEXT, text.replace(line, "").as_bytes());
    let envelope = std::fs::read_to_string(imported.root().join(ENVELOPE)).unwrap();
    let older = {
        let level = format!(r#""text_level": {}"#, akort_design::ir::TEXT_LEVEL);
        envelope.replace(&level, r#""text_level": 0"#)
    };
    assert!(older != envelope, "no level in the envelope");
    write_workspace_file(imported.root(), ENVELOPE, older.as_bytes());
    let older = imported.compile(TEXT, "older.fig").unwrap();
    assert!(older == whole, "an older text left the line out");

    write_workspace_file(imported.root(), TEXT, text.as_bytes());
    std::fs::remove_file(imported.root().join(ENVELOPE)).unwrap();
    let rebuilt = imported.compile(TEXT, "rebuilt.fig").unwrap();
    let (doc, _) = akort_design::kiwi::import_fig(&rebuilt).unwrap();
    let node = doc.nodes.values().find(|node| node.name == "Line").unwrap();
    let vector = node.vector.as_ref().unwrap();
    assert!(vector.network_blob_index.is_some());
    assert_eq!(vector.outline, ["M 0 0 L 50 40"]);
}
