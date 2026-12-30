//! Booleans in a resized instance or a filling cell, each beside the same boolean authored at that size.

use std::fs;

use akort_design::engine::{DesignEngine, RenderRequest, RenderResult};
use akort_design::raster::RenderBackend;
use tempfile::TempDir;

pub const FILE: &str = "s.akd";

pub struct Case {
    pub name: String,
    pub scaled: String,
    pub authored: String,
}

fn board(components: &str, content: &str) -> String {
    format!(
        "design \"B\" version=1 {{\n  {components}\n  artboard \"A\" id=\"a\" x=300 w=200 h=200 fill=#ffffff {{\n    {content}\n  }}\n}}\n"
    )
}

/// `shapes` at the scale (`sx`, `sy`) in a boolean of 40x40 at that scale.
fn boolean(
    op: &str,
    attrs: &str,
    [sx, sy]: [u32; 2],
    shapes: &dyn Fn([u32; 2]) -> String,
) -> String {
    format!(
        "boolean \"Ring\" id=\"ring\" op={op} w={} h={} fill=#111827 {attrs} {{\n{}\n}}",
        40 * sx,
        40 * sy,
        shapes([sx, sy])
    )
}

fn ring([sx, sy]: [u32; 2]) -> String {
    format!(
        "ellipse \"o\" id=\"o\" w={} h={}\nellipse \"n\" id=\"n\" x={} y={} w={} h={}",
        40 * sx,
        40 * sy,
        10 * sx,
        10 * sy,
        20 * sx,
        20 * sy
    )
}

fn apart([sx, sy]: [u32; 2]) -> String {
    format!(
        "rect \"o\" id=\"o\" w={} h={} radius=4\nellipse \"n\" id=\"n\" x={} y={} w={} h={}",
        24 * sx,
        24 * sy,
        12 * sx,
        12 * sy,
        28 * sx,
        28 * sy
    )
}

fn nested([sx, sy]: [u32; 2]) -> String {
    format!(
        "rect \"o\" id=\"o\" w={w} h={h}\nboolean \"In\" id=\"in\" op=exclude x={x} y={y} w={iw} h={ih} {{\nrect \"p\" id=\"p\" w={pw} h={ph}\nellipse \"q\" id=\"q\" x={qx} y={qy} w={pw} h={ph}\n}}",
        w = 40 * sx,
        h = 40 * sy,
        x = 5 * sx,
        y = 5 * sy,
        iw = 30 * sx,
        ih = 30 * sy,
        pw = 20 * sx,
        ph = 20 * sy,
        qx = 10 * sx,
        qy = 10 * sy,
    )
}

fn vector([sx, sy]: [u32; 2]) -> String {
    let at = |x: u32, y: u32| format!("{} {}", x * sx, y * sy);
    format!(
        "rect \"o\" id=\"o\" w={} h={}\nvector \"v\" id=\"v\" x={} y={} w={} h={} path=\"M {} L {} C {} {} {} Z\"",
        40 * sx,
        40 * sy,
        8 * sx,
        8 * sy,
        24 * sx,
        24 * sy,
        at(0, 0),
        at(24, 0),
        at(24, 12),
        at(12, 24),
        at(0, 24)
    )
}

fn shown(op: &str, attrs: &str, [sx, sy]: [u32; 2], shapes: &dyn Fn([u32; 2]) -> String) -> Case {
    let comp = format!(
        "component \"I\" id=\"i\" w=40 h=40 {{\n{}\n}}",
        boolean(op, attrs, [1, 1], shapes)
    );
    let inst = format!(
        "instance \"x\" id=\"x\" component=\"i\" x=10 y=10 w={} h={}",
        40 * sx,
        40 * sy
    );
    Case {
        name: format!("{op} {attrs} {sx}x{sy}"),
        scaled: board(&comp, &inst),
        authored: board("", &boolean(op, "x=10 y=10", [sx, sy], shapes)),
    }
}

/// A quarter-turned rectangle, whose width runs along the height of the boolean, in a mirrored boolean too.
fn turned([sx, sy]: [u32; 2]) -> String {
    let [fx, fy] = [sx as i32, sy as i32];
    let rect = |id: &str, turn: &str, cx: i32, cy: i32| {
        format!(
            "rect \"{id}\" id=\"{id}\" x={} y={} w={} h={} {turn}",
            cx * fx - 10 * fy,
            cy * fy - 5 * fx,
            20 * fy,
            10 * fx
        )
    };
    format!(
        "{}\nboolean \"In\" id=\"in\" op=union w={} h={} flip-x=true {{\n{}\n}}",
        rect("o", "rotation=90", 10, 20),
        40 * fx,
        40 * fy,
        rect("q", "rotation=-90", 15, 15)
    )
}

fn tilted([sx, sy]: [u32; 2]) -> String {
    format!(
        "rect \"o\" id=\"o\" w={} h={}\nrect \"n\" id=\"n\" x={} y={} w={} h={} rotation=30",
        40 * sx,
        40 * sy,
        10 * sx,
        15 * sy,
        20 * sx,
        10 * sy
    )
}

/// A nested boolean that states no size.
fn sizeless([sx, sy]: [u32; 2]) -> String {
    format!(
        "rect \"o\" id=\"o\" w={} h={}\nboolean \"In\" id=\"in\" op=union x={} y={} {{\nrect \"p\" id=\"p\" w={} h={}\n}}",
        40 * sx,
        40 * sy,
        10 * sx,
        10 * sy,
        20 * sx,
        20 * sy
    )
}

pub fn cases() -> Vec<Case> {
    let scale = "constraints=[scale, scale]";
    let mut cases = vec![
        shown("subtract", scale, [4, 4], &ring),
        shown("subtract", "constraints=[stretch, stretch]", [4, 4], &ring),
        shown("subtract", scale, [4, 2], &ring),
        shown("subtract", scale, [3, 4], &nested),
        shown("subtract", scale, [4, 3], &vector),
        shown("union", scale, [4, 1], &turned),
        shown("exclude", scale, [2, 3], &turned),
        shown("subtract", scale, [4, 4], &tilted),
        shown("subtract", scale, [2, 2], &sizeless),
        shown("subtract", scale, [4, 3], &sizeless),
    ];
    for op in ["union", "subtract", "intersect", "exclude"] {
        cases.push(shown(op, scale, [4, 3], &apart));
    }
    for attrs in ["", "min-w=80 min-h=120"] {
        let mut case = shown("subtract", attrs, [2, 3], &ring);
        case.scaled = case.scaled.replace("w=80 h=120\n", "w=40 h=40\n");
        if attrs.is_empty() {
            let resized = "w=40 h=40 { override \"ring\" size=[80, 120] }\n";
            case.scaled = case
                .scaled
                .replace("y=10 w=40 h=40\n", &format!("y=10 {resized}"));
            case.name = "size override".to_owned();
        }
        cases.push(case);
    }
    let cell = |inner: String| {
        let row = "frame \"Row\" id=\"row\" w=160 h=40 layout=row";
        board("", &format!("{row} {{\n{inner}\n}}"))
    };
    cases.push(Case {
        name: "fill".to_owned(),
        scaled: cell(boolean("subtract", "", [1, 1], &ring).replacen("w=40", "w=fill", 1)),
        authored: cell(boolean("subtract", "", [4, 1], &ring)),
    });
    cases
}

pub fn workspace(source: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join(FILE), source).expect("write source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

pub fn shoot(engine: &DesignEngine, backend: RenderBackend, direct: bool) -> RenderResult {
    let req = RenderRequest {
        backend,
        ..RenderRequest::default()
    };
    let result = if direct {
        engine.render_direct(FILE, Some("a"), &req)
    } else {
        engine.render(FILE, Some("a"), &req)
    };
    result.unwrap_or_else(|error| panic!("direct={direct}: {error}"))
}
