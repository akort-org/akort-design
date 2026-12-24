//! What the text says reaches the wire fields of the `.fig`, and comes back as the same text without an envelope.

use akort_design::ir::Transform2D;
use akort_design::kiwi::{
    KiwiValue, decode_binary_schema, decode_fig_container, decode_message, import_fig,
    read_zip_archive,
};
use akort_design::lang::AkDesignFormatter;
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::common::write_workspace_file;

mod turned_parents;

/// Compiles one document without preserved data.
fn compile(source: &str) -> Vec<u8> {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "doc.akdesign", source.as_bytes());
    let engine = akort_design::engine::DesignEngine::new(dir.path()).expect("engine");
    let artifact = engine
        .compile_to_fig("doc.akdesign", None, None)
        .unwrap_or_else(|error| panic!("{error}\n{source}"));
    std::fs::read(dir.path().join(artifact.path)).expect("read artifact")
}

fn text_of(fig: &[u8]) -> String {
    AkDesignFormatter::new().format(&import_fig(fig).expect("import").0)
}

/// Compiles the children of an artboard; the text of the result must build the same nodes and the same text again.
fn stable(children: &str) -> Wire {
    let source = format!(
        "design \"D\" version=1 {{\n  artboard \"Board\" id=\"board\" x=9000.3 y=-700.7 w=600 h=400 {{\n{children}\n  }}\n}}\n"
    );
    let fig = compile(&source);
    let text = text_of(&fig);
    let again = compile(&text);
    // A page gets another number with every build.
    let nodes = |text: &str| -> Vec<String> {
        let lines = text
            .lines()
            .filter(|line| !line.trim().starts_with("page "));
        lines.map(str::to_owned).collect()
    };
    let came_back = nodes(&text_of(&again));
    assert_eq!(came_back, nodes(&text), "the text changes on the way");
    let wire = Wire::of(&fig);
    let rebuilt = Wire::of(&again);
    for (name, node) in wire.named() {
        for field in ["transform", "size", "vectorData", "strokeCap", "strokeJoin"] {
            let (built, came_back) = (node.field(field), rebuilt.node(name).field(field));
            assert_eq!(built, came_back, "`{field}` of `{name}`\n{text}");
        }
    }
    wire
}

/// The decoded message of a `.fig`.
struct Wire(KiwiValue);

impl Wire {
    fn of(fig: &[u8]) -> Self {
        let zip = read_zip_archive(fig).expect("fig zip");
        let container = decode_fig_container(&zip["canvas.fig"]).expect("container");
        let schema = decode_binary_schema(&container.schema_raw).expect("schema");
        Self(decode_message(&schema, "Message", &container.data_raw).expect("message"))
    }

    /// The nodes below the document and its pages.
    fn named(&self) -> impl Iterator<Item = (&str, &KiwiValue)> {
        let nodes = self.0.field("nodeChanges").and_then(KiwiValue::as_array);
        let nodes = nodes.expect("nodeChanges").iter();
        nodes
            .filter(|node| node.field("size").is_some())
            .filter_map(|node| Some((node.field("name")?.as_str()?, node)))
    }

    fn node(&self, name: &str) -> &KiwiValue {
        let mut found = self.named().filter(|(found, _)| *found == name);
        let node = found.next().unwrap_or_else(|| panic!("no node `{name}`"));
        node.1
    }

    fn transform(&self, name: &str) -> Transform2D {
        let matrix = self.node(name).field("transform").expect("transform");
        let at = |field: &str| matrix.field(field).and_then(KiwiValue::as_f32).unwrap();
        Transform2D {
            m00: at("m00"),
            m01: at("m01"),
            m02: at("m02"),
            m10: at("m10"),
            m11: at("m11"),
            m12: at("m12"),
        }
    }
}
