//! `.akd` sources with colour tokens and alphas, and the pixels worked out by hand from the token colours.

use std::fs;

use akort_design::engine::{DesignEngine, RenderRequest, RenderResult};
use akort_design::ir::{RgbaImage, ThemeOverlay};
use akort_design::raster::RenderBackend;
use tempfile::TempDir;

pub const TOKENS: &str = r##"  tokens "Theme" modes=[light, dark] default=light {
    color bg = #c8c8c8 dark=#282828
    color ink = #000000 dark=#c8c8c8
    color brand = #c80000 dark=#0000c8
    color soft = $brand/50%
    color veil = #00000080 dark=#c8c8c880
  }
"##;

pub const MODES: [&str; 2] = ["light", "dark"];

/// `brand` at 0 to 1 and at 1 to 0 over `bg`: every column of the linear box has its own alpha.
pub fn gradients() -> String {
    format!(
        r##"design "G" version=1 {{
{TOKENS}  artboard "root" id="root" w=100 h=80 fill=$bg {{
    rect "linear" id="linear" w=100 h=20 {{ fill linear($brand 0, $brand/0 1) }}
    rect "radial" id="radial" y=20 w=100 h=20 {{ fill radial($brand 0, $brand/0 1) }}
    rect "angular" id="angular" y=40 w=100 h=20 {{ fill angular($brand 0, $brand/0 1) }}
    rect "diamond" id="diamond" y=60 w=100 h=20 {{ fill diamond($brand 0, $brand/0 1) }}
  }}
}}
"##
    )
}

/// The gradients of one mode with literal colours in place of the tokens.
pub fn literal_gradients(mode: usize) -> String {
    let (brand, bg) = [("#c80000", "#c8c8c8"), ("#0000c8", "#282828")][mode];
    gradients()
        .replace("$brand/50%", brand)
        .replace("$brand/0", &format!("{brand}00"))
        .replace("$brand", brand)
        .replace("$bg", bg)
}

/// Column `i` of the linear box has alpha `1 - (i + 0.5) / 100`.
pub const LINEAR: [[(u32, [u8; 3]); 3]; 2] = [
    [
        (0, [200, 1, 1]),
        (50, [200, 101, 101]),
        (99, [200, 199, 199]),
    ],
    [(0, [0, 0, 199]), (50, [20, 20, 119]), (99, [40, 40, 41])],
];

/// Every place that takes a colour: fills, strokes, shadows, overrides.
pub fn paints() -> String {
    format!(
        r##"design "P" version=1 {{
{TOKENS}  styles {{
    effect drop {{ shadow y=8 blur=0 color=$ink/20% }}
    effect lip {{ inner-shadow y=8 blur=0 color=$ink }}
  }}
  component "card" id="card" x=300 w=60 h=60 {{
    rect "x" id="card.x" w=20 h=20 fill=$ink
    text "III" id="card.t" y=24 size=30 weight=900 color=$ink
  }}
  artboard "root" id="root" w=200 h=200 fill=$bg {{
    rect "solid" id="solid" w=20 h=20 fill=$brand/20%
    rect "both" id="both" x=24 w=20 h=20 {{ fill $brand/20% opacity=0.5 }}
    rect "soft" id="soft" x=48 w=20 h=20 fill=$soft/50%
    rect "veil" id="veil" x=72 w=20 h=20 fill=$veil
    rect "veil-half" id="veil-half" x=96 w=20 h=20 fill=$veil/50%
    rect "stroke" id="stroke" x=120 w=20 h=20 {{ stroke $ink/15% weight=6 }}
    rect "alias" id="alias" x=144 w=20 h=20 fill=$soft

    rect "drop" id="drop" y=30 w=20 h=20 fill=$brand {{ shadow y=8 blur=0 color=$ink/20% }}
    rect "drop-plain" id="drop-plain" x=24 y=30 w=20 h=20 fill=$brand {{ shadow y=8 blur=0 color=$ink }}
    rect "inner" id="inner" x=48 y=30 w=20 h=20 fill=$bg {{ inner-shadow y=8 blur=0 color=$ink }}
    rect "inner-half" id="inner-half" x=72 y=30 w=20 h=20 fill=$bg {{ inner-shadow y=8 blur=0 color=$ink/50% }}
    rect "drop-style" id="drop-style" x=96 y=30 w=20 h=20 fill=$brand effect=@drop
    rect "inner-style" id="inner-style" x=120 y=30 w=20 h=20 fill=$bg effect=@lip

    instance "card" id="i" component="card" y=64 {{
      override "card.x" fill=$brand/10%
      override "card.t" color=$ink/60%
    }}
    text "III" id="text" x=70 y=70 size=30 weight=900 color=$ink/60%
    text "" id="span" x=130 y=70 size=30 weight=900 {{ span "III " color=$ink/60% span "III" color=$brand/50% }}
    icon "check" id="icon" x=0 y=130 size=60 color=$ink/20%
    frame "pinned" id="pinned" x=80 y=140 w=20 h=20 mode="Theme:dark" {{
      rect "in-pinned" id="in-pinned" w=20 h=20 fill=$brand/20%
    }}
  }}
}}
"##
    )
}

pub type Probe = (&'static str, u32, u32, [u8; 3], [u8; 3]);
pub type Inks = &'static [[u8; 3]];
pub type Glyph = (&'static str, [u32; 4], Inks, Inks);

/// `(name, x, y, light, dark)`: `source * alpha + bg * (1 - alpha)`.
pub const PAINTS: [Probe; 17] = [
    ("fill 20%", 10, 10, [200, 160, 160], [32, 32, 72]),
    ("20% opacity=0.5", 34, 10, [200, 180, 180], [36, 36, 56]),
    ("alias 50% as /50%", 58, 10, [200, 150, 150], [30, 30, 80]),
    ("own alpha", 82, 10, [100, 100, 100], [120, 120, 120]),
    ("own alpha /50%", 106, 10, [150, 150, 150], [80, 80, 80]),
    ("stroke 15%", 121, 10, [170, 170, 170], [64, 64, 64]),
    ("alias 50%", 154, 10, [200, 100, 100], [20, 20, 120]),
    ("shadow 20%", 10, 54, [160, 160, 160], [72, 72, 72]),
    ("plain shadow", 34, 54, [0, 0, 0], [200, 200, 200]),
    ("inner shadow", 58, 34, [0, 0, 0], [200, 200, 200]),
    ("inner shadow 50%", 82, 34, [100, 100, 100], [120, 120, 120]),
    ("shared drop shadow", 106, 54, [160, 160, 160], [72, 72, 72]),
    ("shared inner shadow", 130, 34, [0, 0, 0], [200, 200, 200]),
    ("below inner shadow", 58, 44, [200, 200, 200], [40, 40, 40]),
    ("override fill 10%", 10, 74, [200, 180, 180], [36, 36, 56]),
    (
        "pinned dark over the root",
        90,
        150,
        [160, 160, 200],
        [32, 32, 72],
    ),
    ("frame", 190, 190, [200, 200, 200], [40, 40, 40]),
];

/// `(name, [x, y, w, h], light, dark)`: the colours of glyph interiors in a box.
pub const GLYPHS: [Glyph; 4] = [
    (
        "override color 60%",
        [0, 88, 60, 40],
        &[[80, 80, 80]],
        &[[136, 136, 136]],
    ),
    (
        "text 60%",
        [70, 70, 55, 40],
        &[[80, 80, 80]],
        &[[136, 136, 136]],
    ),
    (
        "spans 60% and 50%",
        [130, 70, 70, 40],
        &[[80, 80, 80], [200, 100, 100]],
        &[[136, 136, 136], [20, 20, 120]],
    ),
    (
        "icon 20%",
        [0, 130, 60, 60],
        &[[160, 160, 160]],
        &[[72, 72, 72]],
    ),
];

pub fn workspace(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    for (name, text) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write source");
    }
    dir
}

pub fn request(mode: &str, backend: RenderBackend) -> RenderRequest {
    RenderRequest {
        overlay: Some(ThemeOverlay {
            active_modes: [("Theme".to_owned(), mode.to_owned())].into(),
            ..ThemeOverlay::default()
        }),
        backend,
        ..RenderRequest::default()
    }
}

pub fn render(
    engine: &DesignEngine,
    file: &str,
    node: Option<&str>,
    req: &RenderRequest,
    direct: bool,
) -> RenderResult {
    let result = if direct {
        engine.render_direct(file, node, req)
    } else {
        engine.render(file, node, req)
    };
    let result = result.unwrap_or_else(|error| panic!("{file} direct={direct}: {error}"));
    assert_eq!(
        result.backend_used().to_string().to_lowercase(),
        req.backend.to_string().to_lowercase(),
        "{:?}",
        result.output.diagnostics
    );
    result
}

pub fn rgba(image: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    assert!(
        x < image.width && y < image.height,
        "({x},{y}) is outside the image"
    );
    let at = ((y * image.width + x) * 4) as usize;
    image.pixels[at..at + 4].try_into().expect("pixel")
}

fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

pub fn assert_linear(label: &str, image: &RgbaImage, mode: usize) {
    for (x, color) in LINEAR[mode] {
        // The rasterizer blends and dithers in 8 bits, so a ramp is within one step of the exact value.
        let got = rgba(image, x, 10);
        let near = got
            .iter()
            .zip(opaque(color))
            .all(|(g, w)| g.abs_diff(w) <= 1);
        assert!(near, "{label}: column {x}: got {got:?}, want {color:?}");
    }
    if mode == 1 {
        // Light `bg` and `brand` both have red 200; dark never goes above the 40 of dark `bg`, plus one step of dither.
        for y in 0..image.height {
            for x in 0..image.width {
                let px = rgba(image, x, y);
                assert!(
                    px[0] <= 41 && px[1] <= 41,
                    "{label}: light colour {px:?} at ({x},{y})"
                );
            }
        }
    }
}

pub fn assert_paints(label: &str, image: &RgbaImage, mode: usize) {
    let mut wrong = Vec::new();
    for (name, x, y, light, dark) in PAINTS {
        let want = opaque([light, dark][mode]);
        let got = rgba(image, x, y);
        if got != want {
            wrong.push(format!("{name} at ({x},{y}): got {got:?}, want {want:?}"));
        }
    }
    let bg = [[200_u8; 3], [40; 3]][mode];
    for (name, [x0, y0, w, h], light, dark) in GLYPHS {
        let inks = [light, dark][mode];
        let pixels: Vec<[u8; 4]> = (y0..y0 + h)
            .flat_map(|y| (x0..x0 + w).map(move |x| rgba(image, x, y)))
            .collect();
        for ink in inks {
            let exact = pixels.iter().filter(|px| **px == opaque(*ink)).count();
            if exact < 10 {
                wrong.push(format!("{name}: {exact} pixels of {ink:?}"));
            }
        }
        // Anti-aliased edges lie between `bg` and an ink; anything farther out is a wrong alpha.
        let outside = pixels.iter().find(|px| {
            (0..3).any(|c| {
                let all = inks.iter().map(|ink| ink[c]).chain([bg[c]]);
                px[c] < all.clone().min().unwrap_or(0) || px[c] > all.max().unwrap_or(255)
            })
        });
        if let Some(px) = outside {
            wrong.push(format!("{name}: {px:?} is outside of {inks:?} on {bg:?}"));
        }
    }
    assert!(wrong.is_empty(), "{label}:\n{}", wrong.join("\n"));
}
