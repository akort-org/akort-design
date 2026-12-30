//! A turned gradient goes into a `.fig` as a matrix and comes back as the same `angle=`.

use akort_design::engine::DesignEngine;
use akort_design::ir::{AkDesignDocument, PaintKind, ParseMode, Transform2D};
use akort_design::kiwi::{compile_fig, import_fig};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::limits::DesignLimits;
use tempfile::TempDir;

const ANGLES: [&str; 7] = ["0", "45", "135", "180", "270", "33.3", "315"];
const KINDS: [&str; 3] = ["linear", "angular", "diamond"];
const MATRICES: [(&str, &str); 3] = [
    ("scaled", "transform=[0, 2, 0, -1, 0, 1]"),
    ("sheared", "transform=[1, 0, 0, 0.25, 1, 0]"),
    ("moved", "transform=[0, 1, 0.1, -1, 0, 1]"),
];

/// Layer name and the line of its one paint.
fn layers() -> Vec<(String, String)> {
    let mut layers = Vec::new();
    for directive in ["fill", "stroke"] {
        for kind in KINDS {
            let turned = ANGLES.map(|angle| (format!("a{angle}"), format!("angle={angle}deg")));
            let other = MATRICES.map(|(name, matrix)| (name.to_owned(), matrix.to_owned()));
            for (name, turn) in turned.into_iter().chain(other) {
                let weight = if directive == "stroke" {
                    " weight=2"
                } else {
                    ""
                };
                let paint = format!("{directive} {kind}(#000000 0, #ffffff 1) {turn}{weight}");
                layers.push((format!("{directive}-{kind}-{name}"), paint));
            }
        }
    }
    layers
}

fn source() -> String {
    let rects: String = layers()
        .iter()
        .map(|(name, paint)| {
            format!("    rect \"{name}\" id=\"{name}\" w=30 h=10 {{\n      {paint}\n    }}\n")
        })
        .collect();
    format!("design \"G\" version=1 {{\n  artboard \"A\" id=\"a\" w=60 h=40 {{\n{rects}  }}\n}}\n")
}

fn matrix(doc: &AkDesignDocument, name: &str) -> [u32; 6] {
    let mut nodes = doc.nodes.values();
    let node = nodes.find(|node| node.name == name).expect(name);
    let paint = node.fills.first();
    let paint = paint.unwrap_or_else(|| &node.strokes.first().expect(name).paint);
    let (PaintKind::GradientLinear { transform, .. }
    | PaintKind::GradientAngular { transform, .. }
    | PaintKind::GradientDiamond { transform, .. }) = &paint.kind
    else {
        panic!("{name}: {:?}", paint.kind);
    };
    let Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    } = *transform;
    [m00, m01, m02, m10, m11, m12].map(f32::to_bits)
}

fn parse(source: &str) -> AkDesignDocument {
    parse_source(source, None, ParseMode::Strict)
        .unwrap_or_else(|error| panic!("{error}\n{source}"))
        .document
}

fn fmt(source: &str) -> String {
    let parsed = parse_source(source, None, ParseMode::Strict).expect("parse");
    AkDesignFormatter::new()
        .format_source(source, &parsed, ParseMode::Strict, &DesignLimits::default())
        .expect("format")
}

/// The paint line of the layer called `name`.
fn paint_line<'a>(text: &'a str, name: &str) -> &'a str {
    let mut lines = text.lines();
    let quoted = format!("\"{name}\"");
    lines
        .find(|line| line.contains(&quoted))
        .unwrap_or_else(|| panic!("no layer {name}\n{text}"));
    let mut own = lines.take_while(|line| line.trim() != "}");
    own.find(|line| line.contains('('))
        .unwrap_or_else(|| panic!("{name}: no paint\n{text}"))
}

#[test]
fn turned_gradients_come_back_from_a_fig_bit_for_bit_and_as_angles() {
    let authored = parse(&source());
    let fig = compile_fig(&authored, &Default::default(), None).expect("build");
    let (imported, _) = import_fig(&fig).expect("import");
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(dir.path().join("in.fig"), &fig).expect("write");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    engine.import("in.fig", "doc").expect("import");
    let text = std::fs::read_to_string(dir.path().join("doc.akd")).expect("imported text");
    let reread = parse(&text);
    let mut wrong = Vec::new();
    for (name, _) in layers() {
        let wanted = matrix(&authored, &name);
        for (route, doc) in [("import_fig", &imported), ("imported text", &reread)] {
            let got = matrix(doc, &name);
            if got != wanted {
                let [got, wanted] = [got, wanted].map(|bits| bits.map(f32::from_bits));
                wrong.push(format!("{name}, {route}: {got:?} instead of {wanted:?}"));
            }
        }
        let line = paint_line(&text, &name);
        let (_, turn) = name.rsplit_once('-').expect("name");
        let is_right = match turn.strip_prefix('a') {
            // 90 is the identity and is not written.
            Some("90") => !line.contains("angle=") && !line.contains("transform="),
            Some(angle) => {
                line.contains(&format!("angle={angle}deg")) && !line.contains("transform=")
            }
            None => line.contains("transform=[") && !line.contains("angle="),
        };
        if !is_right {
            wrong.push(format!("{name}: {line}"));
        }
    }
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
    let once = fmt(&text);
    assert_eq!(fmt(&once), once);
    let of_source = fmt(&source());
    assert_eq!(fmt(&of_source), of_source);
}
