//! Cells of Figma's calibration export `blend-cal` as documents on both backends: stacks of fills, layers of every mode
//! and faded frames.

use akort_design::ir::{
    BlendMode, ColorRgba, FigmaRounding, GradientStop, NodeKind, NodeRecord, Paint, PaintKind,
    Transform2D,
};
use akort_design::raster::RenderBackend;

use crate::{Scene, filled, node, pixel_at, require_gpu_or_skip, solid};

type Rgb = [u8; 3];

const GROUND: Rgb = [219, 200, 163];
const INK: Rgb = [97, 158, 211];

/// A mode, and what the plugin's export shows at 100 % and at 40 %.
const MODES: [(BlendMode, Rgb, Rgb); 17] = [
    (BlendMode::Darken, [97, 158, 163], [170, 183, 163]),
    (BlendMode::Multiply, [83, 124, 135], [165, 170, 152]),
    (BlendMode::LinearBurn, [61, 103, 119], [156, 161, 145]),
    (BlendMode::ColorBurn, [160, 166, 144], [195, 186, 155]),
    (BlendMode::Lighten, [219, 200, 211], [219, 200, 182]),
    (BlendMode::Screen, [233, 234, 239], [225, 214, 193]),
    (BlendMode::LinearDodge, [255, 255, 255], [255, 255, 247]),
    (BlendMode::ColorDodge, [255, 255, 255], [233, 222, 200]),
    (BlendMode::Overlay, [210, 213, 223], [216, 205, 187]),
    (BlendMode::SoftLight, [215, 210, 201], [217, 204, 178]),
    (BlendMode::HardLight, [167, 213, 223], [198, 205, 187]),
    (BlendMode::Difference, [122, 42, 48], [180, 137, 117]),
    (BlendMode::Exclusion, [149, 110, 104], [191, 164, 140]),
    (BlendMode::Hue, [178, 208, 234], [202, 203, 191]),
    (BlendMode::Saturation, [237, 198, 123], [226, 199, 147]),
    (BlendMode::Color, [162, 212, 255], [196, 205, 200]),
    (BlendMode::Luminosity, [163, 144, 107], [197, 178, 141]),
];

/// The cells of [`MODES`] that differ in Figma's own export.
const EXPORT: [(BlendMode, f32, Rgb); 3] = [
    (BlendMode::SoftLight, 1.0, [215, 210, 202]),
    (BlendMode::ColorBurn, 0.4, [196, 186, 155]),
    (BlendMode::Luminosity, 0.4, [197, 177, 141]),
];

/// Two solids with their opacities in a Normal frame, its opacity, and what the plugin's and Figma's export show.
type Stack = ([(Rgb, f32); 2], f32, [Rgb; 2]);

const FRAMES: [Stack; 8] = [
    (
        [([198, 66, 30], 1.0), ([200, 51, 47], 0.5)],
        0.3,
        [[214, 157, 125]; 2],
    ),
    (
        [([111, 35, 182], 1.0), ([74, 100, 108], 0.5)],
        0.3,
        [[182, 160, 157], [182, 160, 158]],
    ),
    (
        [([179, 56, 153], 1.0), ([105, 194, 177], 0.5)],
        0.3,
        [[197, 177, 163]; 2],
    ),
    (
        [([74, 29, 206], 1.0), ([92, 201, 30], 0.5)],
        0.3,
        [[179, 174, 149]; 2],
    ),
    (
        [([174, 28, 116], 0.44), ([201, 86, 26], 0.18)],
        0.62,
        [[206, 148, 137], [207, 148, 138]],
    ),
    (
        [([51, 66, 179], 0.44), ([61, 118, 74], 0.18)],
        0.62,
        [[163, 161, 156], [164, 161, 157]],
    ),
    (
        [([58, 112, 30], 0.44), ([145, 183, 81], 0.18)],
        0.3,
        [[198, 190, 145]; 2],
    ),
    (
        [([172, 208, 222], 0.23), ([152, 144, 58], 0.5)],
        0.3,
        [[208, 192, 149]; 2],
    ),
];

/// Two fills of one node with their opacities, and what they show if stored one by one and if stored once.
type Pair = ([(Rgb, f32); 2], [Rgb; 2]);

const PAIRS: [Pair; 8] = [
    (
        [([124, 212, 25], 1.0), ([199, 246, 136], 0.1)],
        [[132, 216, 37], [131, 215, 36]],
    ),
    (
        [([81, 36, 86], 1.0), ([96, 173, 50], 0.1)],
        [[83, 49, 83], [82, 50, 82]],
    ),
    (
        [([185, 143, 199], 1.0), ([216, 31, 51], 0.37)],
        [[197, 101, 145], [196, 102, 144]],
    ),
    (
        [([69, 188, 41], 1.0), ([31, 58, 77], 0.18)],
        [[63, 164, 48], [62, 165, 47]],
    ),
    (
        [([188, 74, 160], 0.31), ([238, 120, 158], 0.18)],
        [[214, 154, 162], [215, 153, 161]],
    ),
    (
        [([247, 78, 53], 0.44), ([15, 101, 181], 0.37)],
        [[152, 129, 139], [151, 130, 140]],
    ),
    (
        [([175, 70, 28], 0.23), ([43, 199, 15], 0.5)],
        [[125, 184, 73], [126, 185, 74]],
    ),
    (
        [([104, 83, 9], 0.44), ([121, 213, 152], 0.37)],
        [[152, 172, 116], [151, 173, 117]],
    ),
];

const SIDE: u32 = 8;

fn rgba([r, g, b]: Rgb, alpha: f32) -> [f32; 4] {
    let unit = |byte: u8| f32::from(byte) / 255.0;
    [unit(r), unit(g), unit(b), alpha]
}

fn cell(column: usize, row: usize) -> [f32; 4] {
    let side = SIDE as f32;
    [column as f32 * side, row as f32 * side, side, side]
}

/// How far tiny-skia, which rounds translucent fills in its own way, may be off.
const TRANSLUCENT_SLACK: u8 = 1;

/// Renders `nodes` on the ground colour and compares the middle of every cell.
fn assert_cells(
    nodes: Vec<NodeRecord>,
    inner: Vec<NodeRecord>,
    rounding: FigmaRounding,
    cells: &[(String, [usize; 2], Rgb)],
    cpu_slack: u8,
) {
    let (width, height) = ((17 * SIDE) as f32, (2 * SIDE) as f32);
    let ground = filled(
        "ground",
        NodeKind::Rectangle,
        [0.0, 0.0, width, height],
        rgba(GROUND, 1.0),
    );
    let nodes = [vec![ground], nodes].concat();
    let mut scene = Scene::board(width, height, nodes).with_nodes(inner);
    scene.rounding = rounding;
    for backend in [RenderBackend::Cpu, RenderBackend::Gpu] {
        let image = scene.render(backend).image;
        for (name, [column, row], [r, g, b]) in cells {
            let [x, y] = [column, row].map(|at| *at as u32 * SIDE + SIDE / 2);
            let found = pixel_at(&image, x, y);
            let expected = [*r, *g, *b, 255];
            let slack = if backend == RenderBackend::Cpu {
                cpu_slack
            } else {
                0
            };
            let is_near = found
                .iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= slack);
            assert!(
                is_near,
                "{backend} {rounding:?} {name}: {found:?} is not {expected:?}"
            );
        }
    }
}

const ROUNDINGS: [FigmaRounding; 2] = [FigmaRounding::Plugin, FigmaRounding::Export];

#[test]
fn layers_of_every_mode_show_the_bytes_of_figma() {
    if !require_gpu_or_skip("layers_of_every_mode_show_the_bytes_of_figma") {
        return;
    }
    for rounding in ROUNDINGS {
        let (mut nodes, mut cells) = (Vec::new(), Vec::new());
        for (column, (mode, full, faint)) in MODES.into_iter().enumerate() {
            for (row, (opacity, plugin)) in [(1.0, full), (0.4, faint)].into_iter().enumerate() {
                let name = format!("{mode:?} {opacity}");
                let mut layer = filled(
                    &name,
                    NodeKind::Rectangle,
                    cell(column, row),
                    rgba(INK, 1.0),
                );
                (layer.blend_mode, layer.opacity) = (mode, opacity);
                nodes.push(layer);
                let other = EXPORT
                    .iter()
                    .find(|cell| (cell.0, cell.1) == (mode, opacity));
                let expected = match (rounding, other) {
                    (FigmaRounding::Export, Some(cell)) => cell.2,
                    _ => plugin,
                };
                cells.push((name, [column, row], expected));
            }
        }
        assert_cells(nodes, Vec::new(), rounding, &cells, 0);
    }
}

#[test]
fn faded_normal_frames_show_the_bytes_of_figma() {
    if !require_gpu_or_skip("faded_normal_frames_show_the_bytes_of_figma") {
        return;
    }
    for (rounding, which) in ROUNDINGS.into_iter().zip([0, 1]) {
        let (mut nodes, mut inner, mut cells) = (Vec::new(), Vec::new(), Vec::new());
        for (column, (solids, opacity, expected)) in FRAMES.into_iter().enumerate() {
            let name = format!("frame{column}");
            let mut frame = node(&name, NodeKind::Frame, cell(column, 0));
            (frame.blend_mode, frame.opacity) = (BlendMode::Normal, opacity);
            for (at, (ink, alpha)) in solids.into_iter().enumerate() {
                let mut child = node(&format!("{name}-{at}"), NodeKind::Rectangle, cell(0, 0));
                child.fills = vec![solid(rgba(ink, alpha))];
                child.blend_mode = BlendMode::PassThrough;
                frame.children.push(child.id.clone());
                inner.push(child);
            }
            nodes.push(frame);
            cells.push((name, [column, 0], expected[which]));
        }
        assert_cells(nodes, inner, rounding, &cells, TRANSLUCENT_SLACK);
    }
}

/// The cell H4: a fill of the mode Screen meets the fill below it, not a layer.
#[test]
fn a_screen_fill_shows_the_bytes_of_figma() {
    if !require_gpu_or_skip("a_screen_fill_shows_the_bytes_of_figma") {
        return;
    }
    let mut target = filled(
        "target",
        NodeKind::Rectangle,
        cell(0, 0),
        rgba([120, 60, 200], 1.0),
    );
    target.fills.push(solid(rgba(INK, 1.0)));
    target.fills[1].blend_mode = BlendMode::Screen;
    target.blend_mode = BlendMode::PassThrough;
    for rounding in ROUNDINGS {
        let cells = [("H4".to_owned(), [0, 0], [171, 181, 246])];
        assert_cells(vec![target.clone()], Vec::new(), rounding, &cells, 0);
    }
}

fn constant_gradient(ink: Rgb, opacity: f32) -> Paint {
    let [r, g, b, a] = rgba(ink, 1.0);
    let stop = |position| GradientStop {
        position,
        color: ColorRgba::new(r, g, b, a),
        token_ref: None,
    };
    Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![stop(0.0), stop(1.0)],
            transform: Transform2D::identity(),
            interpolation: Default::default(),
        },
        opacity,
        ..solid([0.0; 4])
    }
}

/// The cells A and B, and in the second row the same colours with a constant gradient on top, which Figma stores once.
#[test]
fn solids_are_stored_one_by_one_and_a_constant_gradient_with_the_solid_below_it() {
    let test = "solids_are_stored_one_by_one_and_a_constant_gradient_with_the_solid_below_it";
    if !require_gpu_or_skip(test) {
        return;
    }
    let (mut nodes, mut cells) = (Vec::new(), Vec::new());
    for (column, ([(low, below), (high, above)], expected)) in PAIRS.into_iter().enumerate() {
        let faded = |ink, opacity| Paint {
            opacity,
            ..solid(rgba(ink, 1.0))
        };
        let tops = [faded(high, above), constant_gradient(high, above)];
        for (row, (top, expected)) in tops.into_iter().zip(expected).enumerate() {
            let name = format!("pair{column}-{row}");
            let mut target = node(&name, NodeKind::Rectangle, cell(column, row));
            target.fills = vec![faded(low, below), top];
            target.blend_mode = BlendMode::PassThrough;
            nodes.push(target);
            cells.push((name, [column, row], expected));
        }
    }
    for rounding in ROUNDINGS {
        assert_cells(
            nodes.clone(),
            Vec::new(),
            rounding,
            &cells,
            TRANSLUCENT_SLACK,
        );
    }
}
