//! `.akd` boards that one gradient covers, and what their pixels must show at each angle.

use std::fs;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::ir::RgbaImage;
use akort_design::raster::{RasterOutput, RenderBackend};
use tempfile::TempDir;

pub const SQUARE: [u32; 2] = [64, 64];
pub const WIDE: [u32; 2] = [96, 32];
pub const BLACK_TO_WHITE: &str = "#000000 0, #ffffff 1";
pub const BAND: u32 = 12;

/// The angle as written in `angle=`, and the matrix that it stands for on a linear paint.
pub const LINEAR_180: [&str; 2] = ["angle=180deg", "transform=[0, 1, 0, -1, 0, 1]"];

pub fn board([w, h]: [u32; 2], paint: &str) -> String {
    format!(
        "design \"A\" version=1 {{\n  artboard \"root\" id=\"root\" w={w} h={h} fill=#ffffff {{\n    rect \"r\" id=\"r\" w={w} h={h} {{\n      {paint}\n    }}\n  }}\n}}\n"
    )
}

pub fn fill(kind: &str, turn: &str) -> String {
    format!("fill {kind}({BLACK_TO_WHITE}) {turn}")
}

pub fn stroke(kind: &str, turn: &str) -> String {
    format!("stroke {kind}({BLACK_TO_WHITE}) {turn} weight={BAND} align=inside")
}

/// An engine over its own directory, so that no cache is shared between two spellings.
pub fn engine(source: &str) -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join("a.akd"), source).expect("write source");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    (dir, engine)
}

pub fn shoot(source: &str, backend: RenderBackend, direct: bool) -> RasterOutput {
    let (_dir, engine) = engine(source);
    let req = RenderRequest {
        backend,
        ..RenderRequest::default()
    };
    let result = if direct {
        engine.render_direct("a.akd", Some("root"), &req)
    } else {
        engine.render("a.akd", Some("root"), &req)
    };
    let result = result.unwrap_or_else(|error| panic!("{source}: {error}"));
    let used = result.backend_used().to_string().to_lowercase();
    assert_eq!(used, backend.to_string().to_lowercase());
    result.output
}

/// The grey of the pixel at unit place `[u, v]`, whose channels have to agree.
pub fn grey(image: &RgbaImage, [u, v]: [f32; 2]) -> i32 {
    let x = ((u * image.width as f32) as u32).min(image.width - 1);
    let y = ((v * image.height as f32) as u32).min(image.height - 1);
    let at = ((y * image.width + x) * 4) as usize;
    let [r, g, b, a] = [0, 1, 2, 3].map(|c| i32::from(image.pixels[at + c]));
    assert!(
        a == 255 && (r - g).abs() <= 2 && (g - b).abs() <= 2,
        "({x},{y}) {r} {g} {b} {a}"
    );
    g
}

fn near(what: &str, image: &RgbaImage, at: [f32; 2], wanted: i32) {
    let got = grey(image, at);
    assert!(
        (got - wanted).abs() <= 10,
        "{what}: {got} at {at:?}, wanted about {wanted}"
    );
}

/// The dark edge, the light edge, and no change along the other axis; `degrees` is a quarter turn.
pub fn assert_quarter(degrees: u32, image: &RgbaImage, along: &[f32]) {
    let what = format!("angle {degrees} on {}x{}", image.width, image.height);
    let place = |t: f32, other: f32| match degrees {
        0 => [other, 1.0 - t],
        90 => [t, other],
        180 => [other, t],
        270 => [1.0 - t, other],
        _ => panic!("{degrees} is not a quarter turn"),
    };
    for &other in along {
        near(&what, image, place(0.0, other), 0);
        near(&what, image, place(0.999, other), 255);
    }
    for t in [0.0, 0.25, 0.5, 0.75, 0.999] {
        let values = along.iter().map(|&other| grey(image, place(t, other)));
        let (least, most) = values.fold((255, 0), |(a, b), v| (a.min(v), b.max(v)));
        assert!(most - least <= 3, "{what}: {least}..{most} across t={t}");
    }
}

/// Corner to corner: the two other corners are mid-grey; `degrees` is 45 or 135.
pub fn assert_diagonal(degrees: u32, image: &RgbaImage) {
    let what = format!("angle {degrees} on {}x{}", image.width, image.height);
    let flip = |[u, v]: [f32; 2]| match degrees {
        135 => [u, v],
        45 => [u, 1.0 - v],
        _ => panic!("{degrees} is not a diagonal"),
    };
    for (at, wanted) in [
        ([0.0, 0.0], 0),
        ([1.0, 1.0], 255),
        ([1.0, 0.0], 128),
        ([0.0, 1.0], 128),
    ] {
        near(&what, image, flip(at), wanted);
    }
}
